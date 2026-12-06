// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! End-to-end integration tests for cloud-authoritative `Skill` storage, owner-pinned
//! incremental GC, `ObserveTopic::Skills`, `Zone 0B` / `Zone B0C` awareness, read-only Bot
//! built-in (`read_skill`), `SyscallScope::Skills` write scoping, and `EXTENSION_ONLY` readonly auth.

use std::collections::BTreeMap;
use std::sync::Arc;

use kernel::bot::BotSender;
use kernel::capability::{Capability, CapabilityGroupMeta};
use kernel::gateway::TokenPolicy;
use kernel::observe::{ObserveRecv, ObserveSubscription};
use kernel::store::{BlobStore, BotPatch, BotPolicy, BotPolicyPatch, EventStore, StateStore};
use kernel::{CancelToken, Clock, Kernel, KernelDeps};
use proto::capability::{CapabilityExposure, CapabilitySpec, InterruptPolicy};
use proto::event::{BlobData, EventKind, Part, Priority};
use proto::observe::{ObserveEvent, ObserveFilter, ObserveTopic};
use proto::policy::{BotPolicyLayer, CapabilitySelector, MOUNT_POLICY_LAYER, PolicyRule};
use proto::skill::{SkillListResponse, SkillPutFile, SkillPutRequest, SkillRecord};
use proto::wire::ControlRequest;
use proto::{BlobId, BotId, ExtensionId, ExtensionPermissions, SourceId, SyscallScope};
use serde_json::{Value, json};

use crate::TestResult;
use crate::harness::{
    ScriptedStep, StaticCapability, TestHarness, call_turn, concat_parts_text, send_text_frame,
    text_turn,
};

fn make_group_cap(name: &str, out: &str) -> Arc<dyn Capability> {
    Arc::new(StaticCapability {
        spec: CapabilitySpec {
            name: name.to_owned(),
            description: format!("test tool {name}"),
            params_schema: json!({"type": "object"}),
            locks: Vec::new(),
            interrupt_policy: InterruptPolicy::Cancel,
        },
        output: out.to_owned(),
    })
}

async fn control_rpc(
    kernel: &Kernel,
    token: &str,
    op: &str,
    payload: Value,
) -> proto::wire::ControlResponse {
    kernel
        .gateway()
        .handle_control(
            token,
            ControlRequest {
                op: op.to_owned(),
                payload,
            },
            &CancelToken::new(),
        )
        .await
}

async fn recv_skills_changed_root(
    sub: &mut ObserveSubscription,
) -> Result<String, Box<dyn std::error::Error>> {
    match sub.recv().await {
        ObserveRecv::Event(ObserveEvent::SkillsChanged { root_sha256 }) => Ok(root_sha256),
        other => Err(format!("expected SkillsChanged event, got {other:?}").into()),
    }
}

async fn put_blob_str(
    h: &TestHarness,
    mime: &str,
    name: &str,
    text: &str,
) -> Result<BlobId, kernel::KernelError> {
    h.blobs
        .put(BlobData::new(
            mime,
            Some(name.to_owned()),
            text.as_bytes().to_vec(),
        ))
        .await
}

async fn collect_bot_cap_results(
    h: &TestHarness,
    bot_id: &BotId,
) -> Result<Vec<(String, bool, String)>, kernel::KernelError> {
    let events = h
        .events
        .list_since(kernel::store::Timeline::Bot(bot_id.as_str()), 0, 50)
        .await?;
    Ok(events
        .iter()
        .filter_map(|ev| match &ev.kind {
            EventKind::CapabilityResult {
                call_id,
                parts,
                is_error,
            } => Some((call_id.clone(), *is_error, concat_parts_text(parts))),
            _ => None,
        })
        .collect())
}

fn put_file(path: &str, blob_id: &BlobId, executable: bool) -> SkillPutFile {
    SkillPutFile {
        path: path.to_owned(),
        blob_id: blob_id.clone(),
        executable,
    }
}

#[tokio::test]
async fn skill_storage_incremental_tree_shared_pins_gc_and_recovery() -> TestResult {
    let h = TestHarness::new();
    let admin = "admin-tok";
    h.kernel
        .gateway()
        .set_memory_token(admin, TokenPolicy::full(SourceId::new("cli:admin")?))?;
    let mut obs = h
        .kernel
        .observe()
        .subscribe(ObserveFilter::topics([ObserveTopic::Skills]));

    let md_v1 = put_blob_str(&h, "text/markdown", "SKILL.md", "# PDF v1").await?;
    let shared_ref = put_blob_str(&h, "text/markdown", "guide.md", "# Shared Guide").await?;
    let old_script =
        put_blob_str(&h, "text/x-shellscript", "old.sh", "#!/bin/sh\necho v1\n").await?;

    let rec_v1 = h
        .kernel
        .skills()
        .put(SkillPutRequest {
            name: "pdf-report".to_owned(),
            description: "Generate structured PDF reports".to_owned(),
            files: vec![
                put_file("scripts/old.sh", &old_script, true),
                put_file("SKILL.md", &md_v1, false),
                put_file("references/guide.md", &shared_ref, false),
            ],
            content: None,
        })
        .await?;
    assert_eq!(rec_v1.files[0].path, "SKILL.md");
    assert_eq!(rec_v1.files[1].path, "references/guide.md");
    assert_eq!(rec_v1.files[2].path, "scripts/old.sh");
    assert_eq!(
        recv_skills_changed_root(&mut obs).await?,
        h.kernel.skills().root_sha256()
    );

    let peer_md = put_blob_str(&h, "text/markdown", "SKILL.md", "# Peer").await?;
    let _ = h
        .kernel
        .skills()
        .put(SkillPutRequest {
            name: "shared-peer".to_owned(),
            description: "Peer sharing guide".to_owned(),
            files: vec![
                put_file("SKILL.md", &peer_md, false),
                put_file("references/guide.md", &shared_ref, false),
            ],
            content: None,
        })
        .await?;
    let _ = recv_skills_changed_root(&mut obs).await?;

    // Lightweight summary list + `if_none_match` short-circuit.
    let list_full: SkillListResponse = serde_json::from_value(
        control_rpc(&h.kernel, admin, "skill.list", json!({}))
            .await
            .payload,
    )?;
    assert!(!list_full.unchanged && list_full.skills.len() == 2);
    let list_hit: SkillListResponse = serde_json::from_value(
        control_rpc(
            &h.kernel,
            admin,
            "skill.list",
            json!({ "if_none_match": list_full.root_sha256 }),
        )
        .await
        .payload,
    )?;
    assert!(list_hit.unchanged);
    assert!(
        list_hit.skills.is_empty(),
        "expected empty skills on unchanged hit: {:?}",
        list_hit.skills
    );

    // Incremental update: replace SKILL.md, keep shared_ref, drop old_script -> sweep old blobs.
    let md_v2 = put_blob_str(&h, "text/markdown", "SKILL.md", "# PDF v2").await?;
    let rec_v2 = h
        .kernel
        .skills()
        .put(SkillPutRequest {
            name: "pdf-report".to_owned(),
            description: "Generate structured PDF reports".to_owned(),
            files: vec![
                put_file("SKILL.md", &md_v2, false),
                put_file("references/guide.md", &shared_ref, false),
            ],
            content: None,
        })
        .await?;
    assert_ne!(rec_v2.tree_sha256, rec_v1.tree_sha256);
    assert!(!h.blobs.head(&md_v1).await?.pinned && !h.blobs.head(&old_script).await?.pinned);
    assert!(h.blobs.head(&md_v2).await?.pinned && h.blobs.head(&shared_ref).await?.pinned);

    h.clock.advance_ms(80 * 3_600_000);
    assert!(h.kernel.sweep_expired_blobs().await? >= 2);
    assert!(h.blobs.head(&md_v1).await.is_err() && h.blobs.head(&old_script).await.is_err());
    assert!(h.blobs.head(&md_v2).await.is_ok() && h.blobs.head(&shared_ref).await.is_ok());

    verify_recovery_and_shared_delete(&h, &rec_v2.tree_sha256, &shared_ref).await
}

async fn verify_recovery_and_shared_delete(
    h: &TestHarness,
    expected_pdf_tree: &str,
    shared_ref: &BlobId,
) -> TestResult {
    let expected_root = h.kernel.skills().root_sha256();
    let recovered = Kernel::with_clock(
        TestHarness::default_config(),
        Arc::clone(&h.clock) as Arc<dyn Clock>,
        KernelDeps {
            events: Arc::clone(&h.events) as Arc<dyn EventStore>,
            bots: Arc::clone(&h.bots) as Arc<dyn kernel::store::BotStore>,
            state: Arc::clone(&h.state) as Arc<dyn StateStore>,
            blobs: Arc::clone(&h.blobs) as Arc<dyn BlobStore>,
            secrets: None,
            oracle: Arc::clone(&h.oracle) as Arc<dyn kernel::oracle::Oracle>,
            telemetry: Arc::clone(&h.telemetry) as Arc<dyn kernel::telemetry::Telemetry>,
        },
    );
    let _ = recovered.recover().await?;
    assert_eq!(recovered.skills().root_sha256(), expected_root);
    assert_eq!(
        recovered.skills().get("pdf-report").map(|r| r.tree_sha256),
        Some(expected_pdf_tree.to_owned())
    );

    assert!(h.kernel.skills().delete("pdf-report").await?);
    assert!(h.blobs.head(shared_ref).await?.pinned);
    assert!(h.kernel.skills().delete("shared-peer").await?);
    assert!(!h.blobs.head(shared_ref).await?.pinned);
    Ok(())
}

async fn seed_zone_awareness_fixture(h: &TestHarness) -> Result<SkillRecord, kernel::KernelError> {
    h.kernel.capabilities().register_group(
        CapabilityGroupMeta {
            name: "cal".to_owned(),
            exposure: CapabilityExposure::Bot,
            claim: Some("Calendar tools".to_owned()),
            instructions: Some("CAL_MANUAL".to_owned()),
        },
        vec![make_group_cap("free_slots", "ok")],
    )?;
    h.kernel.capabilities().register_group(
        CapabilityGroupMeta {
            name: "repo_a".to_owned(),
            exposure: CapabilityExposure::Bot,
            claim: Some("Repo A tools".to_owned()),
            instructions: Some("REPO_A_MANUAL".to_owned()),
        },
        vec![make_group_cap("exec", "ok")],
    )?;
    let pdf = h
        .kernel
        .skills()
        .put(SkillPutRequest {
            name: "pdf-report".to_owned(),
            description: "Generate PDF reports".to_owned(),
            files: Vec::new(),
            content: Some("# PDF Report\nInstructions".to_owned()),
        })
        .await?;
    let _ = h
        .kernel
        .skills()
        .put(SkillPutRequest {
            name: "internal-audit".to_owned(),
            description: "Internal compliance checks".to_owned(),
            files: Vec::new(),
            content: Some("# Audit\nSecret steps".to_owned()),
        })
        .await?;
    Ok(pdf)
}

#[tokio::test]
async fn skill_foreground_zone0b_bot_zoneb0c_and_patch_mount_preservation() -> TestResult {
    let h = TestHarness::new();
    let pdf = seed_zone_awareness_fixture(&h).await?;
    let (session, _rx) = h.connect_channel("cli:fg", "cli", "fg-tok")?;

    send_text_frame(&h, &session, "fg-1", "spawn analyst").await?;
    h.oracle.push_step(
        "foreground",
        ScriptedStep::turn(call_turn(
            "sp_1",
            "spawn",
            json!({
                "name": "analyst",
                "role": "PDF specialist",
                "groups": ["cal"],
                "skills": ["pdf-report"]
            }),
        )),
    );
    h.oracle
        .push_step("foreground", ScriptedStep::turn(text_turn("spawned")));
    let _ = h.kernel.step().await?;

    let fg_reqs = h.oracle.recorded_requests();
    let fg_req = fg_reqs.first().ok_or("missing foreground request")?;
    let fg_sys = concat_parts_text(&fg_req.system);
    assert!(fg_sys.contains("# Delegatable Bot Skills"));
    assert!(fg_sys.contains("- pdf-report: Generate PDF reports"));
    assert!(fg_sys.contains("- internal-audit: Internal compliance checks"));
    assert!(!fg_sys.contains(&pdf.tree_sha256) && !fg_sys.contains("sha256:"));
    for bot_only in ["read_skill", "install_skill", "delete_skill"] {
        assert!(!fg_req.capability_names.iter().any(|n| n == bot_only));
    }

    let bot_id = h
        .kernel
        .bots()
        .roster_snapshot()
        .first()
        .ok_or("expected spawned bot in roster")?
        .id
        .clone();
    let mut priv_layers = BTreeMap::new();
    priv_layers.insert(
        "privacy".to_owned(),
        Some(BotPolicyLayer {
            capabilities: Some(PolicyRule::All {
                deny: vec![CapabilitySelector::Tool("query_bots".to_owned())],
            }),
            ..BotPolicyLayer::default()
        }),
    );
    let _ = h
        .kernel
        .bots()
        .patch(
            &bot_id,
            BotPatch {
                policy: Some(BotPolicyPatch {
                    layers: priv_layers,
                    in_roster: None,
                }),
                ..BotPatch::default()
            },
        )
        .await?;

    // Turn 2: `patch_bot(skills)` preserves `mount.capabilities` (`cal`) AND sibling `"privacy"`.
    send_text_frame(&h, &session, "fg-2", "update skills").await?;
    h.oracle.push_step(
        "foreground",
        ScriptedStep::turn(call_turn(
            "pb_1",
            "patch_bot",
            json!({ "bot_id": bot_id.as_str(), "skills": ["pdf-report", "internal-audit"] }),
        )),
    );
    h.oracle
        .push_step("foreground", ScriptedStep::turn(text_turn("patched")));
    let _ = h.kernel.step().await?;

    let after_skills = h.kernel.bots().get(&bot_id).await?.ok_or("missing bot")?;
    assert!(after_skills.policy.layers.contains_key("privacy"));
    assert!(
        after_skills
            .policy
            .allows_capability("cal__free_slots", "cal", None)
    );
    assert!(
        !after_skills
            .policy
            .allows_capability("repo_a__exec", "repo_a", None)
    );
    assert!(after_skills.policy.allows_skill("internal-audit", None));

    // Turn 3: `patch_bot(groups: null, skills: ["pdf-report"])` clears only capabilities, then Bot wakes.
    send_text_frame(&h, &session, "fg-3", "narrow skills").await?;
    h.oracle.push_step(
        "foreground",
        ScriptedStep::turn(call_turn(
            "pb_2",
            "patch_bot",
            json!({ "bot_id": bot_id.as_str(), "groups": null, "skills": ["pdf-report"] }),
        )),
    );
    h.oracle
        .push_step("foreground", ScriptedStep::turn(text_turn("narrowed")));
    let _ = h.kernel.step().await?;

    verify_bot_zone_b0c_projection(&h, &bot_id).await
}

async fn verify_bot_zone_b0c_projection(h: &TestHarness, bot_id: &BotId) -> TestResult {
    let after_clear = h.kernel.bots().get(bot_id).await?.ok_or("missing bot")?;
    let mount_layer = after_clear
        .policy
        .layers
        .get(MOUNT_POLICY_LAYER)
        .ok_or("mount layer must stay present for skills")?;
    assert!(mount_layer.capabilities.is_none() && mount_layer.skills.is_some());
    assert!(after_clear.policy.layers.contains_key("privacy"));

    h.oracle
        .push_step("bot", ScriptedStep::turn(text_turn("ready")));
    h.kernel
        .bots()
        .talk(
            &BotSender::foreground(),
            bot_id,
            vec![Part::text("check skills")],
            Priority::Normal,
        )
        .await?;
    h.wait_until_bots_idle().await;

    let reqs = h.oracle.recorded_requests();
    let bot_req = reqs
        .iter()
        .find(|r| r.model == "bot")
        .ok_or("missing bot inference request")?;
    let bot_sys = concat_parts_text(&bot_req.system);
    assert!(bot_sys.contains("# Available Skills"));
    assert!(bot_sys.contains("- pdf-report: Generate PDF reports"));
    assert!(!bot_sys.contains("internal-audit"));
    assert!(!bot_sys.contains("sha256:"));
    assert!(bot_req.capability_names.iter().any(|n| n == "read_skill"));
    for removed in ["install_skill", "delete_skill"] {
        assert!(
            !bot_req.capability_names.iter().any(|n| n == removed),
            "kernel must not expose removed write built-in '{removed}' to Bots"
        );
    }
    Ok(())
}

#[tokio::test]
async fn skill_bot_read_skill_enforces_policy_hard_gates() -> TestResult {
    let h = TestHarness::new();
    let doc_md = put_blob_str(&h, "text/markdown", "SKILL.md", "# Public Doc\nMain guide").await?;
    let api_md = put_blob_str(
        &h,
        "text/markdown",
        "api.md",
        "# API Reference\nGET /health",
    )
    .await?;
    let _ = h
        .kernel
        .skills()
        .put(SkillPutRequest {
            name: "public-doc".to_owned(),
            description: "Public documentation helper".to_owned(),
            files: vec![
                put_file("SKILL.md", &doc_md, false),
                put_file("references/api.md", &api_md, false),
            ],
            content: None,
        })
        .await?;
    let _ = h
        .kernel
        .skills()
        .put(SkillPutRequest {
            name: "secret-ops".to_owned(),
            description: "Restricted operations".to_owned(),
            files: Vec::new(),
            content: Some("# Secret Ops\nTop secret".to_owned()),
        })
        .await?;

    let mut layers = BTreeMap::new();
    layers.insert(
        MOUNT_POLICY_LAYER.to_owned(),
        BotPolicyLayer {
            skills: Some(PolicyRule::allow_skills(["public-doc"])),
            ..BotPolicyLayer::default()
        },
    );
    let restricted = h
        .kernel
        .bots()
        .spawn(
            &BotSender::foreground(),
            "restricted".to_owned(),
            "Limited reader".to_owned(),
            None,
            None,
            Some(BotPolicy {
                layers,
                in_roster: true,
            }),
        )
        .await?;

    for (cid, name, args) in [
        ("c1", "read_skill", json!({ "name": "public-doc" })),
        (
            "c2",
            "read_skill",
            json!({ "name": "public-doc", "path": "references/api.md" }),
        ),
        ("c3", "read_skill", json!({ "name": "secret-ops" })),
    ] {
        h.oracle
            .push_step("bot", ScriptedStep::turn(call_turn(cid, name, args)));
    }
    h.oracle
        .push_step("bot", ScriptedStep::turn(text_turn("done")));

    h.kernel
        .bots()
        .talk(
            &BotSender::foreground(),
            &restricted.id,
            vec![Part::text("exercise")],
            Priority::Normal,
        )
        .await?;
    h.wait_until_bots_idle().await;

    let results = collect_bot_cap_results(&h, &restricted.id).await?;
    assert_eq!(results.len(), 3);
    assert!(
        !results[0].1
            && results[0].2.contains("Main guide")
            && results[0].2.contains("references/api.md")
    );
    assert!(!results[1].1 && results[1].2.contains("GET /health"));
    assert!(results[2].1 && results[2].2.contains("not permitted"));
    assert!(h.kernel.skills().get("secret-ops").is_some());
    Ok(())
}

#[tokio::test]
async fn skill_syscall_scope_grants_supervised_extension_write_without_opening_remote_nodes()
-> TestResult {
    let h = TestHarness::new();
    let script_blob = put_blob_str(
        &h,
        "text/x-shellscript",
        "run.sh",
        "#!/bin/sh\necho ext-ok\n",
    )
    .await?;
    let entry_blob = put_blob_str(&h, "text/markdown", "SKILL.md", "# Ext Authored").await?;

    let mut skills_perms = ExtensionPermissions::minimal(ExtensionId::new("workspace")?);
    skills_perms.syscalls.insert(SyscallScope::Skills);
    let skills_ext_tok = "tok-ext-with-skills-scope";
    h.kernel
        .gateway()
        .set_memory_token(skills_ext_tok, TokenPolicy::extension(skills_perms))?;

    // Extension with `SyscallScope::Skills` can create, update, and delete cloud skills.
    let put_v1 = control_rpc(
        &h.kernel,
        skills_ext_tok,
        "skill.put",
        json!({
            "name": "ext-authored",
            "description": "Created by scoped extension",
            "content": "# v1"
        }),
    )
    .await;
    assert!(
        put_v1.ok,
        "expected SyscallScope::Skills put ok: {put_v1:?}"
    );

    let put_v2 = control_rpc(
        &h.kernel,
        skills_ext_tok,
        "skill.put",
        json!({
            "name": "ext-authored",
            "description": "Updated by scoped extension",
            "files": [
                { "path": "SKILL.md", "blob_id": entry_blob.as_str() },
                { "path": "scripts/run.sh", "blob_id": script_blob.as_str(), "executable": true }
            ]
        }),
    )
    .await;
    assert!(
        put_v2.ok,
        "expected SyscallScope::Skills update ok: {put_v2:?}"
    );

    // Unrestricted Bot reads the skill via kernel read-only `read_skill`.
    let reader = h
        .kernel
        .bots()
        .spawn(
            &BotSender::foreground(),
            "reader".to_owned(),
            "Skill reader".to_owned(),
            None,
            None,
            None,
        )
        .await?;
    h.oracle.push_step(
        "bot",
        ScriptedStep::turn(call_turn(
            "r1",
            "read_skill",
            json!({ "name": "ext-authored", "path": "scripts/run.sh" }),
        )),
    );
    h.oracle
        .push_step("bot", ScriptedStep::turn(text_turn("read")));
    h.kernel
        .bots()
        .talk(
            &BotSender::foreground(),
            &reader.id,
            vec![Part::text("read script")],
            Priority::Normal,
        )
        .await?;
    h.wait_until_bots_idle().await;
    let results = collect_bot_cap_results(&h, &reader.id).await?;
    assert_eq!(results.len(), 1);
    assert!(!results[0].1 && results[0].2.contains("echo ext-ok"));

    let del = control_rpc(
        &h.kernel,
        skills_ext_tok,
        "skill.delete",
        json!({ "name": "ext-authored" }),
    )
    .await;
    assert!(del.ok && del.payload["deleted"] == true);
    assert!(h.kernel.skills().get("ext-authored").is_none());
    Ok(())
}

#[tokio::test]
async fn skill_control_plane_auth_extension_only_and_zero_arc_cycles() -> TestResult {
    let h = TestHarness::new();
    let admin_tok = "tok-admin";
    let ext_only_tok = "tok-remote-node";
    let local_ext_tok = "tok-local-ext";
    let data_only_tok = "tok-data-only";

    h.kernel
        .gateway()
        .set_memory_token(admin_tok, TokenPolicy::full(SourceId::new("cli:admin")?))?;
    h.kernel.gateway().set_memory_token(
        ext_only_tok,
        TokenPolicy::extension_only(SourceId::new("node:mac-remote")?),
    )?;
    h.kernel.gateway().set_memory_token(
        local_ext_tok,
        TokenPolicy::extension(ExtensionPermissions::minimal(ExtensionId::new("viewer")?)),
    )?;
    h.kernel.gateway().set_memory_token(
        data_only_tok,
        TokenPolicy::data_only(SourceId::new("cli:reader")?),
    )?;

    let put_resp = control_rpc(
        &h.kernel,
        admin_tok,
        "skill.put",
        json!({ "name": "aws-cdk", "description": "AWS CDK IaC guidelines", "content": "# CDK\nUse L2." }),
    )
    .await;
    assert!(put_resp.ok, "operator skill.put failed: {put_resp:?}");
    let created: SkillRecord = serde_json::from_value(put_resp.payload["skill"].clone())?;
    assert_eq!(created.name, "aws-cdk");

    // Generic `PlaneAccess::EXTENSION_ONLY` remote node: readonly metadata OK; writes & sensitive ops denied.
    for (op, payload) in [
        ("skill.list", json!({})),
        ("skill.get", json!({ "name": "aws-cdk" })),
        ("status", json!({})),
    ] {
        assert!(control_rpc(&h.kernel, ext_only_tok, op, payload).await.ok);
    }
    for (op, payload) in [
        (
            "skill.put",
            json!({ "name": "evil", "description": "x", "content": "y" }),
        ),
        ("skill.delete", json!({ "name": "aws-cdk" })),
        ("config.get", json!({})),
        ("token.list", json!({})),
    ] {
        let resp = control_rpc(&h.kernel, ext_only_tok, op, payload).await;
        assert!(!resp.ok && resp.payload["code"] == "unauthorized");
    }

    // Minimal local extension: readonly skill ops OK; writes denied.
    assert!(
        control_rpc(&h.kernel, local_ext_tok, "skill.list", json!({}))
            .await
            .ok
    );
    assert!(
        control_rpc(
            &h.kernel,
            local_ext_tok,
            "skill.get",
            json!({ "name": "aws-cdk" })
        )
        .await
        .ok
    );
    for (op, payload) in [
        (
            "skill.put",
            json!({ "name": "evil", "description": "x", "content": "y" }),
        ),
        ("skill.delete", json!({ "name": "aws-cdk" })),
    ] {
        let resp = control_rpc(&h.kernel, local_ext_tok, op, payload).await;
        assert!(!resp.ok && resp.payload["code"] == "unauthorized");
    }

    // `DATA_ONLY` denied; operator delete succeeds.
    let data_resp = control_rpc(&h.kernel, data_only_tok, "skill.list", json!({})).await;
    assert!(!data_resp.ok && data_resp.payload["code"] == "unauthorized");
    let del_resp = control_rpc(
        &h.kernel,
        admin_tok,
        "skill.delete",
        json!({ "name": "aws-cdk" }),
    )
    .await;
    assert!(del_resp.ok && del_resp.payload["deleted"] == true);

    // Zero `Arc` reference cycles after `Kernel` drop.
    let weak_skills = Arc::downgrade(h.kernel.skills());
    let weak_bots = Arc::downgrade(h.kernel.bots());
    drop(h);
    assert!(
        weak_skills.upgrade().is_none(),
        "SkillRegistry leaked via Arc cycle"
    );
    assert!(
        weak_bots.upgrade().is_none(),
        "BotPool leaked via Arc cycle"
    );
    Ok(())
}
