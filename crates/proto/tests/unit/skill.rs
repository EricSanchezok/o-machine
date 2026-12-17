// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Unit contract tests for `proto::skill`, `SignalTopic::Skills`, and reserved `"skill"` namespaces.

use proto::permissions::{
    RESERVED_CLI_COMMANDS, RESERVED_CONTROL_NAMESPACES, is_valid_control_namespace,
};
use proto::signal::{Signal, SignalFilter, SignalTopic};
use proto::skill::{
    MAX_SKILL_DESCRIPTION_CHARS, MAX_SKILL_FILES, MAX_SKILL_TOTAL_BYTES, RemoteSkillSpec,
    ResolvedSkillMetadata, SKILL_ENTRY_FILE, SkillFile, SkillFrontmatter, SkillListResponse,
    SkillPutFile, SkillPutRequest, SkillRecord, infer_skill_name_from_path, is_valid_sha256_digest,
    is_valid_skill_file_path, is_valid_skill_name, parse_skill_frontmatter, resolve_skill_metadata,
};
use proto::wire::ExtensionClientFrame;
use proto::{BlobId, BotId, SourceId, UpcallKind};
use serde_json::json;

use crate::TestResult;

fn sample_digest(ch: char) -> String {
    format!("sha256:{}", ch.to_string().repeat(64))
}

#[test]
fn skill_names_paths_and_digests_validate_strictly() {
    for valid in ["a", "pdf-report", "aws-cdk-v2", "0-9", &"a".repeat(64)] {
        assert!(
            is_valid_skill_name(valid),
            "expected valid skill name '{valid}'"
        );
    }
    for invalid in [
        "",
        "-lead",
        "trail-",
        "double--dash",
        "Upper",
        "under_score",
        "space name",
        "slash/name",
        &"a".repeat(65),
    ] {
        assert!(
            !is_valid_skill_name(invalid),
            "expected invalid skill name '{invalid}' rejected"
        );
    }

    for valid in [
        "SKILL.md",
        "references/api.md",
        "scripts/render.py",
        "assets/logo-v2.png",
        "a/b/c/file.txt",
    ] {
        assert!(
            is_valid_skill_file_path(valid),
            "expected valid skill path '{valid}'"
        );
    }
    for invalid in [
        "",
        "/SKILL.md",
        "references/",
        "a//b.md",
        ".",
        "..",
        "references/../secret.txt",
        "references\\api.md",
        "bad\0null.md",
        "bad:colon.md",
        "bad*star.md",
        "CON",
        "references/nul.txt",
        "COM1.sh",
        "trailing ",
        "trailing.",
    ] {
        assert!(
            !is_valid_skill_file_path(invalid),
            "expected invalid skill path '{invalid}' rejected"
        );
    }

    assert!(is_valid_sha256_digest(&sample_digest('a')));
    assert!(!is_valid_sha256_digest("sha256:abc"));
    assert!(!is_valid_sha256_digest(&sample_digest('A')));
    assert!(!is_valid_sha256_digest(&"a".repeat(64)));
}

#[test]
fn skill_record_validates_invariants_summarizes_and_rejects_unknown_fields() -> TestResult {
    let b1 = BlobId::new(sample_digest('1'))?;
    let b2 = BlobId::new(sample_digest('2'))?;
    let record = SkillRecord {
        requires: Vec::new(),
        name: "pdf-report".to_owned(),
        description: "Generate structured PDF reports".to_owned(),
        source: Some(SourceId::new("ext:mcp")?),
        tree_sha256: sample_digest('9'),
        files: vec![
            SkillFile {
                path: SKILL_ENTRY_FILE.to_owned(),
                blob_id: b1.clone(),
                size_bytes: 512,
                executable: false,
            },
            SkillFile {
                path: "scripts/render.py".to_owned(),
                blob_id: b2.clone(),
                size_bytes: 1024,
                executable: true,
            },
        ],
        updated_at: 1_700_000_000_000,
    };
    record.validate().map_err(std::io::Error::other)?;

    let summary = record.to_summary();
    assert_eq!(summary.name, "pdf-report");
    assert_eq!(summary.description, "Generate structured PDF reports");
    assert_eq!(summary.source, record.source);
    assert_eq!(summary.tree_sha256, record.tree_sha256);
    assert_eq!(summary.file_count, 2);
    assert_eq!(summary.total_bytes, 1536);

    let rt: SkillRecord = serde_json::from_str(&serde_json::to_string(&record)?)?;
    assert_eq!(rt, record);

    // Reject missing SKILL.md.
    let mut no_entry = record.clone();
    no_entry.files.retain(|f| f.path != SKILL_ENTRY_FILE);
    assert!(no_entry.validate().is_err());

    // Reject unsorted / duplicate file paths.
    let mut unsorted = record.clone();
    unsorted.files.reverse();
    assert!(unsorted.validate().is_err());

    let mut duplicate = record.clone();
    duplicate.files.push(duplicate.files[1].clone());
    assert!(duplicate.validate().is_err());

    // Reject oversized description, too many files, and total byte overflow.
    let mut long_desc = record.clone();
    long_desc.description = "x".repeat(MAX_SKILL_DESCRIPTION_CHARS + 1);
    assert!(long_desc.validate().is_err());

    let mut too_many = record.clone();
    too_many.files = (0..=MAX_SKILL_FILES)
        .map(|idx| SkillFile {
            path: if idx == 0 {
                SKILL_ENTRY_FILE.to_owned()
            } else {
                format!("f_{idx:04}.txt")
            },
            blob_id: b1.clone(),
            size_bytes: 1,
            executable: false,
        })
        .collect();
    too_many.files.sort_by(|a, b| a.path.cmp(&b.path));
    assert!(too_many.validate().is_err());

    let mut too_big = record;
    too_big.files[0].size_bytes = MAX_SKILL_TOTAL_BYTES + 1;
    assert!(too_big.validate().is_err());

    let list_unchanged = SkillListResponse {
        root_sha256: sample_digest('f'),
        unchanged: true,
        skills: Vec::new(),
    };
    let list_json = serde_json::to_value(&list_unchanged)?;
    assert_eq!(list_json.get("unchanged"), Some(&json!(true)));
    assert!(list_json.get("skills").is_none());
    let list_rt: SkillListResponse = serde_json::from_value(list_json)?;
    assert_eq!(list_rt, list_unchanged);

    assert!(
        serde_json::from_value::<SkillPutRequest>(json!({
            "name": "a",
            "description": "b",
            "content": "hi",
            "extra": true
        }))
        .is_err()
    );
    Ok(())
}

#[test]
fn skill_put_request_and_interface_requirement_validation() -> TestResult {
    let b1 = BlobId::new(sample_digest('1'))?;
    let put = SkillPutRequest {
        name: "pdf-report".to_owned(),
        description: "Generate PDFs".to_owned(),
        files: vec![SkillPutFile {
            path: SKILL_ENTRY_FILE.to_owned(),
            blob_id: b1,
            executable: false,
        }],
        content: None,
        requires: vec![proto::InterfaceRequirement {
            interface: proto::InterfaceContract::parse("workspace@1.0")?,
            operations: vec!["exec".to_owned()],
        }],
    };
    let put_rt: SkillPutRequest = serde_json::from_str(&serde_json::to_string(&put)?)?;
    assert_eq!(put_rt, put);

    assert!(proto::validate_interface_requirements(&put.requires).is_ok());
    assert!(
        proto::validate_interface_requirements(&[proto::InterfaceRequirement {
            interface: proto::InterfaceContract::parse("workspace@1.0")?,
            operations: Vec::new(),
        }])
        .is_err()
    );
    assert!(
        proto::validate_interface_requirements(&[proto::InterfaceRequirement {
            interface: proto::InterfaceContract::parse("workspace@1.0")?,
            operations: vec!["exec".to_owned(), "exec".to_owned()],
        }])
        .is_err()
    );
    assert!(
        proto::validate_interface_requirements(&[proto::InterfaceRequirement {
            interface: proto::InterfaceContract::parse("workspace@1.0")?,
            operations: vec!["bad op".to_owned()],
        }])
        .is_err()
    );
    let dup = vec![
        proto::InterfaceRequirement {
            interface: proto::InterfaceContract::parse("work@1.0")?,
            operations: vec!["exec".to_owned()],
        },
        proto::InterfaceRequirement {
            interface: proto::InterfaceContract::parse("work@1.0")?,
            operations: vec!["proc".to_owned()],
        },
    ];
    let Err(err) = proto::validate_interface_requirements(&dup) else {
        return Err("duplicate interface requirement must fail".into());
    };
    assert!(err.contains("duplicate interface requirement"));
    Ok(())
}

#[test]
fn signal_topic_skills_and_reserved_skill_namespace_contracts() -> TestResult {
    assert!(RESERVED_CONTROL_NAMESPACES.contains(&"skill"));
    assert!(RESERVED_CLI_COMMANDS.contains(&"skill"));
    assert!(!is_valid_control_namespace("skill"));

    let ev = Signal::SkillsChanged {
        root_sha256: sample_digest('c'),
    };
    assert_eq!(ev.topic(), SignalTopic::Skills);
    assert_eq!(ev.bot_id(), None);

    let skills_filter = SignalFilter::topics([SignalTopic::Skills]);
    assert!(skills_filter.wants_facts());
    assert!(!skills_filter.wants_custom());
    assert!(!skills_filter.wants_stream());
    assert!(skills_filter.matches(&ev));
    assert!(SignalFilter::all().matches(&ev));
    assert!(!SignalFilter::topics([SignalTopic::Events]).matches(&ev));
    assert!(
        !SignalFilter::all()
            .with_channel_prefix("feishu:")
            .matches(&ev)
    );
    assert!(
        !SignalFilter::all()
            .with_bot_ids([BotId::new("bot_1")?])
            .matches(&ev)
    );

    let rt: Signal = serde_json::from_str(&serde_json::to_string(&ev)?)?;
    assert_eq!(rt, ev);
    Ok(())
}

#[test]
fn parse_skill_frontmatter_handles_single_quoted_multiline_bom_and_edge_cases() {
    let basic =
        "---\nname: pdf-report\ndescription: Generate structured PDF reports\n---\n# Body\n";
    assert_eq!(
        parse_skill_frontmatter(basic),
        SkillFrontmatter {
            name: Some("pdf-report".to_owned()),
            description: Some("Generate structured PDF reports".to_owned()),
        }
    );

    let bom_crlf_quoted = "\u{feff}---\r\n# comment\r\nname: \"aws-cdk\"\r\ndescription: 'Deploy \"L2\" stacks'\r\nunknown: ignored\r\n---\r\nBody";
    assert_eq!(
        parse_skill_frontmatter(bom_crlf_quoted),
        SkillFrontmatter {
            name: Some("aws-cdk".to_owned()),
            description: Some("Deploy \"L2\" stacks".to_owned()),
        }
    );

    let folded = "---\nname: data-ops\ndescription: >-\n  Run nightly ETL checks\n  and publish audit summaries.\n...\n# Docs";
    assert_eq!(
        parse_skill_frontmatter(folded),
        SkillFrontmatter {
            name: Some("data-ops".to_owned()),
            description: Some("Run nightly ETL checks and publish audit summaries.".to_owned()),
        }
    );

    let literal = "---\nname: code-review\ndescription: |\n  Line one\n  Line two\n---\n";
    assert_eq!(
        parse_skill_frontmatter(literal),
        SkillFrontmatter {
            name: Some("code-review".to_owned()),
            description: Some("Line one\nLine two".to_owned()),
        }
    );

    // Missing or unclosed frontmatter gracefully returns empty fields.
    assert_eq!(
        parse_skill_frontmatter("# Plain markdown without frontmatter"),
        SkillFrontmatter::default()
    );
    assert_eq!(
        parse_skill_frontmatter("---\nname: unclosed\ndescription: oops\n"),
        SkillFrontmatter::default()
    );
}

#[test]
fn resolve_skill_metadata_and_path_inference_enforce_canonical_precedence() {
    assert_eq!(
        infer_skill_name_from_path("drafts/PDF-Editor/"),
        Some("pdf-editor".to_owned())
    );
    assert_eq!(
        infer_skill_name_from_path("notes\\Quick-Note.MD"),
        Some("quick-note".to_owned())
    );
    assert_eq!(infer_skill_name_from_path("."), None);
    assert_eq!(infer_skill_name_from_path(".."), None);

    let md = "---\nname: fm-name\ndescription: Frontmatter summary\n---\n# Body\n";
    assert_eq!(
        resolve_skill_metadata(md, Some("override-name"), None, Some("dir/fallback")),
        Ok(ResolvedSkillMetadata {
            name: "override-name".to_owned(),
            description: "Frontmatter summary".to_owned(),
        })
    );
    assert_eq!(
        resolve_skill_metadata(
            "---\ndescription: Path fallback\n---\n# Body\n",
            None,
            None,
            Some("skills/My-Tool.md"),
        ),
        Ok(ResolvedSkillMetadata {
            name: "my-tool".to_owned(),
            description: "Path fallback".to_owned(),
        })
    );
    let err = resolve_skill_metadata(
        "---\ndescription: Bad name\n---\n",
        Some("bad_underscore"),
        None,
        None,
    )
    .err()
    .unwrap_or_default();
    assert!(err.contains("[a-z0-9-]"));
}

#[test]
fn upcall_kind_skill_and_remote_skill_wire_frames_validate_tags() -> TestResult {
    assert_eq!(UpcallKind::Skill.as_str(), "skill");
    assert_eq!(serde_json::to_string(&UpcallKind::Skill)?, "\"skill\"");

    let spec = RemoteSkillSpec {
        requires: Vec::new(),
        name: "pdf-processing".to_owned(),
        description: "Extract and assemble PDFs".to_owned(),
        files: vec![SkillPutFile {
            path: SKILL_ENTRY_FILE.to_owned(),
            blob_id: BlobId::new(sample_digest('a'))?,
            executable: false,
        }],
    };
    assert!(
        serde_json::from_value::<RemoteSkillSpec>(json!({
            "name": "a",
            "description": "b",
            "files": [],
            "unknown": 1
        }))
        .is_err()
    );

    let sync_frame = ExtensionClientFrame::SkillsSync { skills: vec![spec] };
    let val = serde_json::to_value(&sync_frame)?;
    assert_eq!(val["type"], "skills_sync");
    Ok(())
}
