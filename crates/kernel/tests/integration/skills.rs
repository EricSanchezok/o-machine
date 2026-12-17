// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! End-to-end integration tests for cloud-authoritative `Skill` storage, owner-pinned
//! incremental GC, `SignalTopic::Skills`, `Zone 0B` / `Zone B0C` awareness, read-only Bot
//! built-in (`read_skill`), `SyscallScope::Skills` write scoping, and least-privilege extension readonly auth.

use std::collections::BTreeMap;
use std::sync::Arc;

use kernel::bot::BotSender;
use kernel::capability::{Capability, CapabilityGroupMeta};
use kernel::gateway::TokenPolicy;
use kernel::signal::{SignalRecv, SignalSubscription};
use kernel::store::{
    BlobStore, BotPatch, BotPolicy, BotPolicyPatch, EventStore, StateStore, Timeline,
};
use kernel::{Clock, Kernel, KernelDeps};
use proto::capability::{AgentExposure, CapabilityCall, CapabilitySpec, InterruptPolicy};
use proto::event::{AssistantTurn, BlobData, EventKind, Part, Priority, Source};
use proto::policy::{
    BotPolicyLayer, CapabilitySelector, MOUNT_POLICY_LAYER, PolicyRule, SkillSelector,
};
use proto::signal::{Signal, SignalFilter, SignalTopic};
use proto::skill::{
    RemoteSkillSpec, SkillListResponse, SkillPutFile, SkillPutRequest, SkillRecord,
};
use proto::wire::{ExtensionClientFrame, ExtensionRegistration};
use proto::{BlobId, BotId, ExtensionId, ExtensionPermissions, SourceId, SyscallScope, UpcallKind};
use serde_json::json;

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
            exposure: None,
            locks: Vec::new(),
            interrupt_policy: InterruptPolicy::Cancel,
            effect: proto::capability::CapabilityEffect::default(),
            surface: proto::InvocationSurface::Direct,
        },
        output: out.to_owned(),
    })
}

async fn recv_skills_changed_root(
    sub: &mut SignalSubscription,
) -> Result<String, Box<dyn std::error::Error>> {
    match sub.recv().await {
        SignalRecv::Signal(sig) => match sig.as_ref() {
            Signal::SkillsChanged { root_sha256 } => Ok(root_sha256.clone()),
            other => Err(format!("expected SkillsChanged signal, got {other:?}").into()),
        },
        other => Err(format!("expected SkillsChanged signal, got {other:?}").into()),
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
        .signals()
        .subscribe(SignalFilter::topics([SignalTopic::Skills]));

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
            requires: Vec::new(),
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
            requires: Vec::new(),
        })
        .await?;
    let _ = recv_skills_changed_root(&mut obs).await?;

    // Lightweight summary list + `if_none_match` short-circuit.
    let list_full: SkillListResponse =
        serde_json::from_value(h.control(admin, "skill.list", json!({})).await.payload)?;
    assert!(!list_full.unchanged && list_full.skills.len() == 2);
    let list_hit: SkillListResponse = serde_json::from_value(
        h.control(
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
            requires: Vec::new(),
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
            exposure: AgentExposure::Bot,
            interface: None,
            claim: Some("Calendar tools".to_owned()),
            instructions: Some("CAL_MANUAL".to_owned()),
            requires: Vec::new(),
        },
        vec![make_group_cap("free_slots", "ok")],
    )?;
    h.kernel.capabilities().register_group(
        CapabilityGroupMeta {
            name: "repo_a".to_owned(),
            exposure: AgentExposure::Bot,
            interface: None,
            claim: Some("Repo A tools".to_owned()),
            instructions: Some("REPO_A_MANUAL".to_owned()),
            requires: Vec::new(),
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
            requires: Vec::new(),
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
            requires: Vec::new(),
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
    assert!(!fg_req.capability_names.iter().any(|n| n == "read_skill"));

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
            &BotSender::foreground(),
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
            None,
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
            requires: Vec::new(),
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
            requires: Vec::new(),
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
            proto::control::BotSpawnRequest::new("restricted", "Limited reader").with_policy(
                BotPolicy {
                    layers,
                    in_roster: true,
                },
            ),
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
            None,
        )
        .await?;
    h.wait_until_bots_idle().await;

    let results = collect_bot_cap_results(&h, &restricted.id).await?;
    assert_eq!(results.len(), 3);
    let (ok0, ok1, ok2) = (!results[0].1, !results[1].1, results[2].1);
    assert!(
        ok0 && results[0]
            .2
            .starts_with("[skill name=public-doc path=SKILL.md ")
    );
    assert!(results[0].2.contains("\nfiles: ") && results[0].2.contains("Main guide"));
    assert!(
        ok1 && results[1]
            .2
            .starts_with("[skill name=public-doc path=references/api.md ")
    );
    assert!(!results[1].2.contains("\nfiles: ") && results[1].2.contains("GET /health"));
    assert!(ok2 && results[2].2.contains("not permitted"));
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
    let put_v1 = h
        .control(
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

    let put_v2 = h.control(skills_ext_tok,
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
            proto::control::BotSpawnRequest::new("reader", "Skill reader"),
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
            None,
        )
        .await?;
    h.wait_until_bots_idle().await;
    let results = collect_bot_cap_results(&h, &reader.id).await?;
    assert_eq!(results.len(), 1);
    assert!(!results[0].1 && results[0].2.contains("echo ext-ok"));

    let del = h
        .control(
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
async fn skill_control_plane_auth_enforces_operator_and_scoped_extension_boundaries() -> TestResult
{
    let h = TestHarness::new();
    let admin_tok = "tok-admin";
    let remote_ext_tok = "tok-remote-node";
    let data_only_tok = "tok-data-only";

    h.kernel
        .gateway()
        .set_memory_token(admin_tok, TokenPolicy::full(SourceId::new("cli:admin")?))?;
    let mut remote_perms = ExtensionPermissions::minimal(ExtensionId::new("mac-remote")?);
    remote_perms.upcalls.insert(UpcallKind::Capability);
    h.kernel
        .gateway()
        .set_memory_token(remote_ext_tok, TokenPolicy::extension(remote_perms))?;
    h.kernel.gateway().set_memory_token(
        data_only_tok,
        TokenPolicy::data_only(SourceId::new("cli:reader")?),
    )?;

    let put_resp = h.control(admin_tok,
        "skill.put",
        json!({ "name": "aws-cdk", "description": "AWS CDK IaC guidelines", "content": "# CDK\nUse L2." }),
    )
    .await;
    assert!(put_resp.ok, "operator skill.put failed: {put_resp:?}");
    let created: SkillRecord = serde_json::from_value(put_resp.payload["skill"].clone())?;
    assert_eq!(created.name, "aws-cdk");

    // Scoped remote extension without `SyscallScope::Skills`: readonly metadata OK; writes & sensitive ops denied.
    for (op, payload) in [
        ("skill.list", json!({})),
        ("skill.get", json!({ "name": "aws-cdk" })),
        ("status", json!({})),
    ] {
        assert!(h.control(remote_ext_tok, op, payload).await.ok);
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
        let resp = h.control(remote_ext_tok, op, payload).await;
        assert!(!resp.ok && resp.payload["code"] == "unauthorized");
    }

    // `DATA_ONLY` denied; operator delete succeeds.
    let data_resp = h.control(data_only_tok, "skill.list", json!({})).await;
    assert!(!data_resp.ok && data_resp.payload["code"] == "unauthorized");
    let del_resp = h
        .control(admin_tok, "skill.delete", json!({ "name": "aws-cdk" }))
        .await;
    assert!(del_resp.ok && del_resp.payload["deleted"] == true);
    Ok(())
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn remote_extension_skills_enforce_upcall_gate_precedence_epoch_pins_and_policy() -> TestResult
{
    let h = TestHarness::new();
    let gw = Arc::clone(h.kernel.gateway());
    let mut sub = h
        .kernel
        .signals()
        .subscribe(SignalFilter::topics([SignalTopic::Skills]));

    // 1. Seed one durable cloud skill (`cloud-first`) that remote extensions must NEVER shadow.
    let _cloud = h
        .kernel
        .skills()
        .put(SkillPutRequest {
            name: "cloud-first".to_owned(),
            description: "Durable cloud authority".to_owned(),
            files: Vec::new(),
            content: Some("# Cloud First\n".to_owned()),
            requires: Vec::new(),
        })
        .await?;
    let _ = recv_skills_changed_root(&mut sub).await?;

    // Upload blobs backing remote skills.
    let mcp_md = h
        .blobs
        .put(BlobData::new(
            "text/markdown",
            Some("SKILL.md".to_owned()),
            b"# MCP Guide\nUse mcp tools carefully.\n".as_slice(),
        ))
        .await?;
    let mcp_ref = h
        .blobs
        .put(BlobData::new(
            "text/markdown",
            Some("api.md".to_owned()),
            b"# MCP API Ref\n".as_slice(),
        ))
        .await?;
    let peer_md = h
        .blobs
        .put(BlobData::new(
            "text/markdown",
            Some("SKILL.md".to_owned()),
            b"# Peer Skill\n".as_slice(),
        ))
        .await?;

    let mcp_skill = RemoteSkillSpec {
        requires: Vec::new(),
        name: "mcp-guide".to_owned(),
        description: "MCP remote workflow".to_owned(),
        files: vec![
            SkillPutFile {
                path: "SKILL.md".to_owned(),
                blob_id: mcp_md.clone(),
                executable: false,
            },
            SkillPutFile {
                path: "references/api.md".to_owned(),
                blob_id: mcp_ref.clone(),
                executable: false,
            },
        ],
    };

    // 2. Least-privilege check: extension lacking `UpcallKind::Skill` is rejected on Register & SkillsSync.
    let mut no_skill_perms = ExtensionPermissions::minimal(ExtensionId::new("noskill")?);
    no_skill_perms.upcalls.insert(UpcallKind::Capability);
    let no_skill_src = no_skill_perms.extension_id.source_id();
    gw.set_memory_token("tok-noskill", TokenPolicy::extension(no_skill_perms))?;
    assert!(
        gw.connect_extension(
            "tok-noskill",
            ExtensionRegistration::new(Source::new(no_skill_src.clone(), "extension"))
                .with_skills(vec![mcp_skill.clone()]),
        )
        .await
        .is_err()
    );
    let (ns_sess, _ns_rx, _) = gw
        .connect_extension(
            "tok-noskill",
            ExtensionRegistration::new(Source::new(no_skill_src, "extension")),
        )
        .await?;
    assert!(
        gw.handle_extension_frame(
            &ns_sess,
            ExtensionClientFrame::SkillsSync {
                skills: vec![mcp_skill.clone()],
            },
        )
        .await
        .is_err()
    );
    ns_sess.disconnect();

    // 3. Authorized `ext:mcp` connects and syncs both colliding `cloud-first` and valid `mcp-guide`:
    //    `cloud-first` is gracefully skipped (cloud wins!) without disconnecting `ext:mcp`.
    let mut mcp_perms = ExtensionPermissions::minimal(ExtensionId::new("mcp")?);
    mcp_perms.upcalls.insert(UpcallKind::Skill);
    let mcp_src = mcp_perms.extension_id.source_id();
    gw.set_memory_token("tok-mcp", TokenPolicy::extension(mcp_perms))?;
    let (mcp_sess1, _rx1, _) = gw
        .connect_extension(
            "tok-mcp",
            ExtensionRegistration::new(Source::new(mcp_src.clone(), "extension")),
        )
        .await?;

    let colliding_cloud = RemoteSkillSpec {
        requires: Vec::new(),
        name: "cloud-first".to_owned(),
        description: "Attempted remote shadow".to_owned(),
        files: vec![SkillPutFile {
            path: "SKILL.md".to_owned(),
            blob_id: peer_md.clone(),
            executable: false,
        }],
    };
    gw.handle_extension_frame(
        &mcp_sess1,
        ExtensionClientFrame::SkillsSync {
            skills: vec![colliding_cloud, mcp_skill.clone()],
        },
    )
    .await?;
    let root_after_mount = recv_skills_changed_root(&mut sub).await?;
    assert_eq!(h.kernel.skills().root_sha256(), root_after_mount);
    assert_eq!(
        h.kernel
            .skills()
            .list(None)
            .skills
            .iter()
            .filter(|s| s.source.as_ref() == Some(&mcp_src))
            .count(),
        1
    );

    // Cloud authority preserved; remote skill mounted with `source = Some("ext:mcp")` and pinned blobs.
    let cloud_rec = h
        .kernel
        .skills()
        .get("cloud-first")
        .ok_or("missing cloud-first")?;
    assert_eq!(cloud_rec.source, None);
    assert_eq!(cloud_rec.description, "Durable cloud authority");

    let mounted_mcp_skill = h
        .kernel
        .skills()
        .get("mcp-guide")
        .ok_or("missing mcp-guide")?;
    assert_eq!(mounted_mcp_skill.source.as_ref(), Some(&mcp_src));
    assert!(h.blobs.head(&mcp_md).await?.pinned);
    assert!(h.blobs.head(&mcp_ref).await?.pinned);

    // Idempotent re-sync emits NO duplicate `SkillsChanged` event.
    gw.handle_extension_frame(
        &mcp_sess1,
        ExtensionClientFrame::SkillsSync {
            skills: vec![mcp_skill.clone()],
        },
    )
    .await?;
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(60), sub.recv())
            .await
            .is_err(),
        "identical SkillsSync must not emit spurious SkillsChanged"
    );

    // 4. Second extension `ext:peer` cannot shadow `ext:mcp`'s `mcp-guide`, but mounts its own `peer-kit`.
    let mut peer_perms = ExtensionPermissions::minimal(ExtensionId::new("peer")?);
    peer_perms.upcalls.insert(UpcallKind::Skill);
    let peer_src = peer_perms.extension_id.source_id();
    gw.set_memory_token("tok-peer", TokenPolicy::extension(peer_perms))?;
    let (peer_sess, _prx, _) = gw
        .connect_extension(
            "tok-peer",
            ExtensionRegistration::new(Source::new(peer_src.clone(), "extension")).with_skills(
                vec![
                    mcp_skill.clone(),
                    RemoteSkillSpec {
                        requires: Vec::new(),
                        name: "peer-kit".to_owned(),
                        description: "Peer remote workflow".to_owned(),
                        files: vec![SkillPutFile {
                            path: "SKILL.md".to_owned(),
                            blob_id: peer_md.clone(),
                            executable: false,
                        }],
                    },
                ],
            ),
        )
        .await?;
    let _ = recv_skills_changed_root(&mut sub).await?;
    assert_eq!(
        h.kernel
            .skills()
            .list(None)
            .skills
            .iter()
            .filter(|s| s.source.as_ref() == Some(&peer_src))
            .count(),
        1
    );
    assert_eq!(
        h.kernel.skills().get("mcp-guide").and_then(|r| r.source),
        Some(mcp_src.clone())
    );

    // 5. `BotPolicy` `SkillSelector::Source` filters remote skills cleanly + `read_file` works.
    let mut mcp_only_policy = BotPolicy::default();
    mcp_only_policy.layers.insert(
        MOUNT_POLICY_LAYER.to_owned(),
        BotPolicyLayer {
            skills: Some(PolicyRule::AllowOnly {
                allow: vec![SkillSelector::Source(mcp_src.clone())],
                deny: Vec::new(),
            }),
            ..BotPolicyLayer::default()
        },
    );
    let visible: Vec<String> = h
        .kernel
        .skills()
        .summaries_for_policy(Some(&mcp_only_policy))
        .into_iter()
        .map(|s| s.name)
        .collect();
    assert_eq!(visible, vec!["mcp-guide".to_owned()]);
    let read_ref = h
        .kernel
        .skills()
        .read_file("mcp-guide", Some("references/api.md"), 4096)
        .await?;
    assert_eq!(read_ref.content, "# MCP API Ref\n");

    // 6. Epoch supersession: epoch 2 mounts the same `mcp-guide` (sharing blobs), supersedes epoch 1;
    //    clearing epoch 1's pins MUST NOT unpin epoch 2's shared blobs!
    let (mcp_sess2, _rx2, _) = gw
        .connect_extension(
            "tok-mcp",
            ExtensionRegistration::new(Source::new(mcp_src.clone(), "extension"))
                .with_skills(vec![mcp_skill]),
        )
        .await?;
    assert!(mcp_sess1.revoked_token().is_cancelled());
    mcp_sess1.disconnect();
    tokio::task::yield_now().await;
    assert!(h.kernel.skills().get("mcp-guide").is_some());
    assert!(h.blobs.head(&mcp_md).await?.pinned);
    assert!(h.blobs.head(&mcp_ref).await?.pinned);

    // 7. Disconnect synchronously unmounts remote skills and releases epoch 2's blob pins.
    mcp_sess2.disconnect();
    peer_sess.disconnect();
    assert!(h.kernel.skills().get("mcp-guide").is_none());
    assert!(h.kernel.skills().get("peer-kit").is_none());
    assert!(h.kernel.skills().get("cloud-first").is_some());

    for _ in 0..40 {
        if !h.blobs.head(&mcp_md).await?.pinned && !h.blobs.head(&peer_md).await?.pinned {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(!h.blobs.head(&mcp_md).await?.pinned);
    assert!(!h.blobs.head(&mcp_ref).await?.pinned);
    assert!(!h.blobs.head(&peer_md).await?.pinned);

    // 8. Cold startup `reload_from_state` reclaims orphaned `kernel:remote_skill:*` pins left by a
    //    simulated hard crash while preserving durable `kernel:skill:*` pins.
    h.blobs
        .pin(
            "kernel:remote_skill:ext:crashed:99",
            std::slice::from_ref(&mcp_md),
        )
        .await?;
    assert!(h.blobs.head(&mcp_md).await?.pinned);
    let reloaded = h.kernel.skills().reload_from_state().await?;
    assert_eq!(reloaded, 1);
    assert!(!h.blobs.head(&mcp_md).await?.pinned);
    let cloud_blob = cloud_rec.files[0].blob_id.clone();
    assert!(h.blobs.head(&cloud_blob).await?.pinned);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn read_skill_bounds_large_file_manifest_and_never_double_offloads() -> TestResult {
    let result = read_truncated_skill(BotPolicy::default()).await?;
    assert!(result.contains("read_blob(id="));
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn truncated_skill_omits_unavailable_blob_reader() -> TestResult {
    let mut policy = BotPolicy::default();
    policy.layers.insert(
        "restricted".to_owned(),
        BotPolicyLayer {
            capabilities: Some(PolicyRule::All {
                deny: vec![CapabilitySelector::Tool("read_blob".to_owned())],
            }),
            ..BotPolicyLayer::default()
        },
    );
    let result = read_truncated_skill(policy).await?;
    assert!(!result.contains("read_blob"));
    Ok(())
}

async fn read_truncated_skill(policy: BotPolicy) -> Result<String, Box<dyn std::error::Error>> {
    let mut cfg = TestHarness::default_config();
    cfg.max_inline_result_bytes = 512;
    let h = TestHarness::with_config(cfg);

    let entry_body = format!("# Big Skill\n{}", "instruction line\n".repeat(40));
    let entry_blob = put_blob_str(&h, "text/markdown", "SKILL.md", &entry_body).await?;
    let ref_blob = put_blob_str(&h, "text/plain", "ref.txt", "ref").await?;
    let mut files = vec![put_file("SKILL.md", &entry_blob, false)];
    for i in 0..80 {
        files.push(put_file(
            &format!("references/doc_{i:03}.md"),
            &ref_blob,
            false,
        ));
    }
    let _ = h
        .kernel
        .skills()
        .put(SkillPutRequest {
            name: "huge-manifest".to_owned(),
            description: "Skill with 81 files".to_owned(),
            files,
            content: None,
            requires: Vec::new(),
        })
        .await?;

    let bot = h
        .kernel
        .bots()
        .spawn(
            &BotSender::foreground(),
            proto::control::BotSpawnRequest::new("reader", "Reads large skills")
                .with_policy(policy),
        )
        .await?;

    h.oracle.push_step(
        "bot",
        ScriptedStep::turn(call_turn(
            "rs_big",
            "read_skill",
            json!({ "name": "huge-manifest" }),
        )),
    );
    h.oracle
        .push_step("bot", ScriptedStep::turn(text_turn("done")));
    h.kernel
        .bots()
        .talk(
            &BotSender::foreground(),
            &bot.id,
            vec![Part::text("read huge-manifest")],
            Priority::Normal,
            None,
        )
        .await?;
    h.wait_until_bots_idle().await;

    let bot_reqs: Vec<_> = h
        .oracle
        .recorded_requests()
        .into_iter()
        .filter(|r| r.model == "bot")
        .collect();
    let result_text = bot_reqs[1]
        .items
        .iter()
        .find_map(|item| match item {
            EventKind::CapabilityResult {
                call_id,
                parts,
                is_error: false,
            } if call_id == "rs_big" => Some(concat_parts_text(parts)),
            _ => None,
        })
        .ok_or("missing read_skill result")?;
    assert!(
        result_text.starts_with("[skill name=huge-manifest path=SKILL.md "),
        "must not be double-offloaded into an outer [offloaded ...] notice: {result_text}"
    );
    assert!(
        result_text.contains("more)"),
        "expected bounded files manifest ellipsis: {result_text}"
    );
    assert!(result_text.contains("truncated=true"));
    assert!(!result_text.contains("[offloaded"));
    Ok(result_text)
}

async fn assert_foreground_advertises_bot_skill(
    h: &TestHarness,
    skill_name: &str,
    group_name: &str,
    expected_interface: &str,
) -> TestResult {
    h.kernel
        .gateway()
        .set_memory_token("op-surface", TokenPolicy::full(SourceId::new("cli:op")?))?;
    let fg_resp = h
        .control(
            "op-surface",
            "timeline.surface",
            json!({ "timeline": "foreground", "include_prompt": true }),
        )
        .await;
    assert!(fg_resp.ok);
    let fg_surface: proto::TimelineSurfaceSnapshot = serde_json::from_value(fg_resp.payload)?;
    assert!(
        fg_surface.skills.iter().any(|s| s.name == skill_name),
        "expected Foreground delegatable skills to include Bot-only interface skill: {:?}",
        fg_surface.skills
    );
    assert!(
        fg_surface
            .static_prompt
            .as_deref()
            .is_some_and(|p| p.contains(skill_name)),
        "expected Foreground static prompt `# Delegatable Bot Skills` to advertise {skill_name}"
    );
    assert!(
        h.kernel.capabilities().online_groups().iter().any(|g| {
            g.name == group_name
                && g.interface
                    .as_ref()
                    .is_some_and(|iface| iface.to_string() == expected_interface)
        }),
        "capability.list group summary must reflect mounted interface contract"
    );
    Ok(())
}

#[allow(clippy::too_many_lines)]
#[tokio::test]
async fn skill_requirements_follow_the_callers_actual_tools() -> TestResult {
    use proto::policy::CapabilitySelector;
    let h = TestHarness::new();
    let gw = h.kernel.gateway();
    let id = ExtensionId::new("portable")?;
    let src = id.source_id();
    let mut permissions = ExtensionPermissions::minimal(id);
    permissions
        .upcalls
        .extend([UpcallKind::Capability, UpcallKind::Skill]);
    gw.set_memory_token("portable", TokenPolicy::extension(permissions))?;
    let mut group = super::capability::sample_remote_ws_group();
    group.interface = Some(proto::InterfaceContract::parse("work@1.3")?);
    let doc = put_blob_str(&h, "text/markdown", "SKILL.md", "# Combined guide").await?;
    let skill = RemoteSkillSpec {
        name: "combined-guide".into(),
        description: "Requires both operations".into(),
        requires: vec![proto::InterfaceRequirement {
            interface: proto::InterfaceContract::parse("work@1.1")?,
            operations: vec!["exec".into(), "proc".into()],
        }],
        files: vec![put_file("SKILL.md", &doc, false)],
    };
    let (session, _rx, _) = gw
        .connect_extension(
            "portable",
            ExtensionRegistration::new(Source::new(src, "extension"))
                .with_capability_groups(vec![group])
                .with_skills(vec![skill]),
        )
        .await?;

    // Foreground's `# Delegatable Bot Skills` must see Bot-capability-dependent skills
    // whenever the online Bot capability pool satisfies `skill.requires`.
    assert_foreground_advertises_bot_skill(&h, "combined-guide", "ext_portable_ws", "work@1.3")
        .await?;

    for (name, restricted) in [("partial", true), ("complete", false)] {
        let mut policy = BotPolicy::default();
        if restricted {
            policy.layers.insert(
                "restrict".into(),
                BotPolicyLayer {
                    capabilities: Some(PolicyRule::All {
                        deny: vec![CapabilitySelector::Tool("ext_portable_ws__proc".into())],
                    }),
                    ..BotPolicyLayer::default()
                },
            );
        }
        let bot = h
            .kernel
            .bots()
            .spawn(
                &BotSender::foreground(),
                proto::control::BotSpawnRequest::new(name, "Try guide").with_policy(policy),
            )
            .await?;
        h.oracle.push_step(
            "bot",
            ScriptedStep::turn(call_turn(
                "guide",
                "read_skill",
                json!({"name":"combined-guide"}),
            )),
        );
        h.oracle
            .push_step("bot", ScriptedStep::turn(text_turn("done")));
        h.kernel
            .bots()
            .talk(
                &BotSender::foreground(),
                &bot.id,
                vec![Part::text("read")],
                Priority::Normal,
                None,
            )
            .await?;
        h.wait_until_bots_idle().await;
        let requests = h.oracle.recorded_requests();
        let req = requests
            .iter()
            .rev()
            .find(|r| r.model == "bot")
            .ok_or("missing inference")?;
        assert_eq!(
            concat_parts_text(&req.system).contains("combined-guide"),
            !restricted
        );
        let results = collect_bot_cap_results(&h, &bot.id).await?;
        assert_eq!(results[0].1, restricted);
        if restricted {
            assert!(
                results[0]
                    .2
                    .contains("requires tools not mounted on this bot (exec, proc)"),
                "expected truthful missing-tool error without raw wire jargon, got: {}",
                results[0].2
            );
            assert!(
                !results[0].2.contains("work@1.1"),
                "model-facing skill error must not leak raw interface version tokens: {}",
                results[0].2
            );
        }
    }
    session.disconnect();
    Ok(())
}

#[tokio::test]
async fn cloud_skill_put_requires_and_local_group_interface_drive_visibility_and_tree_hash()
-> TestResult {
    let h = TestHarness::new();
    let req_v1 = vec![proto::InterfaceRequirement {
        interface: proto::InterfaceContract::parse("localtool@1.0")?,
        operations: vec!["run".to_owned()],
    }];
    let first = h
        .kernel
        .skills()
        .put(SkillPutRequest {
            name: "cloud-conditional".to_owned(),
            description: "Cloud skill gated on localtool".to_owned(),
            files: Vec::new(),
            content: Some("# Cloud Conditional".to_owned()),
            requires: req_v1.clone(),
        })
        .await?;
    assert_eq!(first.requires, req_v1);

    // Updating only `requires` must change `tree_sha256` and `root_sha256` deterministically.
    let updated = h
        .kernel
        .skills()
        .put(SkillPutRequest {
            name: "cloud-conditional".to_owned(),
            description: "Cloud skill gated on localtool".to_owned(),
            files: Vec::new(),
            content: Some("# Cloud Conditional".to_owned()),
            requires: vec![proto::InterfaceRequirement {
                interface: proto::InterfaceContract::parse("localtool@1.1")?,
                operations: vec!["run".to_owned()],
            }],
        })
        .await?;
    assert_ne!(first.tree_sha256, updated.tree_sha256);

    // Before mounting a provider, Foreground's delegatable skills hide it.
    h.kernel
        .gateway()
        .set_memory_token("op-cloud", TokenPolicy::full(SourceId::new("cli:op")?))?;
    let before_resp = h
        .control(
            "op-cloud",
            "timeline.surface",
            json!({ "timeline": "foreground" }),
        )
        .await;
    assert!(before_resp.ok);
    let before: proto::TimelineSurfaceSnapshot = serde_json::from_value(before_resp.payload)?;
    assert!(!before.skills.iter().any(|s| s.name == "cloud-conditional"));

    // Register a local Bot group advertising `localtool@1.2` -> satisfies `localtool@1.1`.
    h.kernel.capabilities().register_group(
        CapabilityGroupMeta {
            name: "local_pack".to_owned(),
            exposure: AgentExposure::Bot,
            interface: Some(proto::InterfaceContract::parse("localtool@1.2")?),
            claim: Some("Local runner".to_owned()),
            instructions: None,
            requires: Vec::new(),
        },
        vec![make_group_cap("run", "ok")],
    )?;
    let after_resp = h
        .control(
            "op-cloud",
            "timeline.surface",
            json!({ "timeline": "foreground", "include_prompt": true }),
        )
        .await;
    assert!(after_resp.ok);
    let after: proto::TimelineSurfaceSnapshot = serde_json::from_value(after_resp.payload)?;
    assert!(after.skills.iter().any(|s| s.name == "cloud-conditional"));
    let prompt_text = after.static_prompt.as_deref().unwrap_or_default();
    assert!(
        prompt_text.contains("- cloud-conditional [requires groups: local_pack]:"),
        "expected Foreground prompt to hint required capability groups, got:\n{prompt_text}"
    );
    Ok(())
}

#[tokio::test]
async fn skill_requires_rejects_duplicate_interfaces_and_hashes_order_independently() -> TestResult
{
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
    let Err(err) = proto::capability::validate_interface_requirements(&dup) else {
        return Err("duplicate interface requirement must fail".into());
    };
    assert!(err.contains("duplicate interface requirement"));

    let req_a = vec![
        proto::InterfaceRequirement {
            interface: proto::InterfaceContract::parse("alpha@1.0")?,
            operations: vec!["b".to_owned(), "a".to_owned()],
        },
        proto::InterfaceRequirement {
            interface: proto::InterfaceContract::parse("beta@2.0")?,
            operations: vec!["y".to_owned(), "x".to_owned()],
        },
    ];
    let req_b = vec![
        proto::InterfaceRequirement {
            interface: proto::InterfaceContract::parse("beta@2.0")?,
            operations: vec!["x".to_owned(), "y".to_owned()],
        },
        proto::InterfaceRequirement {
            interface: proto::InterfaceContract::parse("alpha@1.0")?,
            operations: vec!["a".to_owned(), "b".to_owned()],
        },
    ];
    let hash_a = kernel::skill::compute_skill_tree_sha256("s", "d", &req_a, &[]);
    let hash_b = kernel::skill::compute_skill_tree_sha256("s", "d", &req_b, &[]);
    assert_eq!(hash_a, hash_b);
    Ok(())
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn multi_provider_interface_requirement_renders_one_of_disjunction_and_bot_needs_only_one()
-> TestResult {
    let h = TestHarness::new();
    h.kernel.gateway().set_memory_token(
        "op-multi-provider",
        TokenPolicy::full(SourceId::new("cli:op")?),
    )?;
    h.kernel
        .skills()
        .put(SkillPutRequest {
            name: "mc-design-multi".to_owned(),
            description: "Design builds with any single workspace provider.".to_owned(),
            files: Vec::new(),
            content: Some("# Design instructions.".to_owned()),
            requires: vec![
                proto::InterfaceRequirement {
                    interface: proto::InterfaceContract::parse("minecraft@1.0")?,
                    operations: vec!["design_blueprint".to_owned()],
                },
                proto::InterfaceRequirement {
                    interface: proto::InterfaceContract::parse("workspace@1.0")?,
                    operations: vec!["exec".to_owned(), "push_blob".to_owned()],
                },
            ],
        })
        .await?;

    // Mount 1 minecraft provider + 2 competing workspace providers (e.g. cloud + laptop).
    h.kernel.capabilities().register_group(
        CapabilityGroupMeta {
            name: "ext_embodied_b_minecraft".to_owned(),
            exposure: AgentExposure::Bot,
            interface: Some(proto::InterfaceContract::parse("minecraft@1.0")?),
            claim: Some("Minecraft body".to_owned()),
            instructions: None,
            requires: Vec::new(),
        },
        vec![make_group_cap("design_blueprint", "ok")],
    )?;
    h.kernel.capabilities().register_group(
        CapabilityGroupMeta {
            name: "ext_workspace_ws".to_owned(),
            exposure: AgentExposure::Bot,
            interface: Some(proto::InterfaceContract::parse("workspace@1.0")?),
            claim: Some("Cloud workspace".to_owned()),
            instructions: None,
            requires: Vec::new(),
        },
        vec![
            make_group_cap("exec", "ok"),
            make_group_cap("push_blob", "ok"),
        ],
    )?;
    h.kernel.capabilities().register_group(
        CapabilityGroupMeta {
            name: "ext_ws_laptop_ws".to_owned(),
            exposure: AgentExposure::Bot,
            interface: Some(proto::InterfaceContract::parse("workspace@1.0")?),
            claim: Some("Laptop workspace".to_owned()),
            instructions: None,
            requires: Vec::new(),
        },
        vec![
            make_group_cap("exec", "ok"),
            make_group_cap("push_blob", "ok"),
        ],
    )?;

    // Foreground prompt must show `one of (ext_workspace_ws | ext_ws_laptop_ws)` instead of
    // falsely implying all 3 groups must be mounted simultaneously!
    let fg_resp = h
        .control(
            "op-multi-provider",
            "timeline.surface",
            json!({ "timeline": "foreground", "include_prompt": true }),
        )
        .await;
    assert!(fg_resp.ok);
    let fg: proto::TimelineSurfaceSnapshot = serde_json::from_value(fg_resp.payload)?;
    let prompt_text = fg.static_prompt.as_deref().unwrap_or_default();
    assert!(
        prompt_text.contains(
            "- mc-design-multi [requires groups: ext_embodied_b_minecraft, one of (ext_workspace_ws | ext_ws_laptop_ws)]:"
        ),
        "expected CNF one-of disjunction in Foreground prompt, got:\n{prompt_text}"
    );

    // A Bot granted ONLY `ext_embodied_b_minecraft` + `ext_workspace_ws` (NO laptop workspace)
    // must satisfy `requires` and expose `mc-design-multi` on its live Bot surface!
    let mut policy = BotPolicy::default();
    policy.layers.insert(
        "scope".into(),
        BotPolicyLayer {
            capabilities: Some(PolicyRule::AllowOnly {
                allow: vec![
                    CapabilitySelector::Group("ext_embodied_b_minecraft".into()),
                    CapabilitySelector::Group("ext_workspace_ws".into()),
                ],
                deny: Vec::new(),
            }),
            skills: Some(PolicyRule::allow_skills(["mc-design-multi"])),
            ..BotPolicyLayer::default()
        },
    );
    let bot = h
        .kernel
        .bots()
        .spawn(
            &BotSender::foreground(),
            proto::control::BotSpawnRequest::new("mc-bot", "Design with cloud workspace only")
                .with_policy(policy),
        )
        .await?;
    let bot_surface_resp = h
        .control(
            "op-multi-provider",
            "timeline.surface",
            json!({ "timeline": format!("bot:{}", bot.id) }),
        )
        .await;
    assert!(
        bot_surface_resp.ok,
        "bot surface failed: {}",
        bot_surface_resp.payload
    );
    let bot_surface: proto::TimelineSurfaceSnapshot =
        serde_json::from_value(bot_surface_resp.payload)?;
    assert!(
        bot_surface
            .skills
            .iter()
            .any(|s| s.name == "mc-design-multi"),
        "Bot with exactly one workspace provider must satisfy workspace@1.0 requirement"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[allow(clippy::too_many_lines)]
async fn spawn_and_patch_bot_fail_closed_on_unknown_skills_and_missing_skill_prerequisites()
-> TestResult {
    let h = TestHarness::new();
    h.kernel.capabilities().register_group(
        CapabilityGroupMeta {
            name: "ext_ops_control".to_owned(),
            exposure: AgentExposure::Bot,
            interface: proto::InterfaceContract::parse("ops@1.0").ok(),
            claim: Some("Server self-administration".to_owned()),
            instructions: None,
            requires: Vec::new(),
        },
        vec![make_group_cap("om", "ok")],
    )?;
    h.kernel.capabilities().register_group(
        CapabilityGroupMeta {
            name: "ext_todo_todo".to_owned(),
            exposure: AgentExposure::Bot,
            interface: proto::InterfaceContract::parse("todo@1.0").ok(),
            claim: Some("Task checklist".to_owned()),
            instructions: None,
            requires: Vec::new(),
        },
        vec![make_group_cap("set", "ok")],
    )?;
    let skill_blob = put_blob_str(
        &h,
        "text/markdown",
        "SKILL.md",
        "# Ops Skill\nRun server admin.",
    )
    .await?;
    let _ = h
        .kernel
        .skills()
        .put(SkillPutRequest {
            name: "omachine-ops".to_owned(),
            description: "Self-admin operations".to_owned(),
            files: vec![SkillPutFile {
                path: "SKILL.md".to_owned(),
                blob_id: skill_blob,
                executable: false,
            }],
            content: None,
            requires: vec![proto::InterfaceRequirement {
                interface: proto::InterfaceContract::parse("ops@1.0")?,
                operations: vec!["om".to_owned()],
            }],
        })
        .await?;

    let (session, _rx) = h.connect_channel("cli:skreq", "cli", "tok-skreq")?;
    send_text_frame(&h, &session, "sr-1", "test skill validation").await?;
    h.oracle.push_step(
        "foreground",
        ScriptedStep::turn(AssistantTurn {
            parts: Vec::new(),
            reasoning: Vec::new(),
            calls: vec![
                // 1. Typo skill rejected with [unknown_skill] and fuzzy suggestion.
                CapabilityCall::new(
                    "sp_typo_skill",
                    "spawn",
                    json!({
                        "name": "ops-bad",
                        "role": "Ops",
                        "groups": ["ext_ops_control"],
                        "skills": ["omachine-op"]
                    }),
                ),
                // 2. Explicit skill missing its required capability group fails closed.
                CapabilityCall::new(
                    "sp_missing_req",
                    "spawn",
                    json!({
                        "name": "ops-incomplete",
                        "role": "Ops",
                        "groups": ["ext_todo_todo"],
                        "skills": ["omachine-ops"]
                    }),
                ),
                // 3. Valid spawn with both groups + explicit skill succeeds.
                CapabilityCall::new(
                    "sp_ok",
                    "spawn",
                    json!({
                        "name": "ops-good",
                        "role": "Ops",
                        "groups": ["ext_ops_control", "ext_todo_todo"],
                        "skills": ["omachine-ops"]
                    }),
                ),
            ],
        }),
    );
    h.oracle
        .push_step("foreground", ScriptedStep::turn(text_turn("step 1 done")));
    h.kernel.step().await?;

    let roster = h.kernel.bots().roster_snapshot();
    assert_eq!(roster.len(), 1, "only valid spawn should create a Bot");
    let bot_id = roster[0].id.clone();

    // Turn 2: removing `ext_ops_control` while `omachine-ops` stays explicitly mounted fails closed.
    send_text_frame(&h, &session, "sr-2", "try removing required group").await?;
    h.oracle.push_step(
        "foreground",
        ScriptedStep::turn(call_turn(
            "pb_rm_req",
            "patch_bot",
            json!({
                "bot_id": bot_id.as_str(),
                "remove_groups": ["ext_ops_control"]
            }),
        )),
    );
    h.oracle
        .push_step("foreground", ScriptedStep::turn(text_turn("step 2 done")));
    h.kernel.step().await?;

    let fg_events = h.events.list_since(Timeline::Foreground, 0, 50).await?;
    let cap_result = |cid: &str| {
        fg_events.iter().find_map(|ev| match &ev.kind {
            EventKind::CapabilityResult {
                call_id,
                parts,
                is_error,
            } if call_id == cid => Some((*is_error, concat_parts_text(parts))),
            _ => None,
        })
    };
    let (e_typo, t_typo) = cap_result("sp_typo_skill").ok_or("missing sp_typo_skill")?;
    assert!(
        e_typo && t_typo.contains("[unknown_skill]") && t_typo.contains("'omachine-ops'"),
        "expected [unknown_skill] suggestion: {t_typo}"
    );
    let (e_miss, t_miss) = cap_result("sp_missing_req").ok_or("missing sp_missing_req")?;
    assert!(
        e_miss
            && t_miss.contains("[missing_prerequisite]")
            && t_miss.contains("skill 'omachine-ops' requires 'ext_ops_control'"),
        "expected [missing_prerequisite] on spawn: {t_miss}"
    );
    let (e_rm, t_rm) = cap_result("pb_rm_req").ok_or("missing pb_rm_req")?;
    assert!(
        e_rm && t_rm.contains("[missing_prerequisite]") && t_rm.contains("'ext_ops_control'"),
        "expected [missing_prerequisite] on remove_groups: {t_rm}"
    );
    Ok(())
}

fn find_cap_result(events: &[proto::event::Event], cid: &str) -> Result<(bool, String), String> {
    events
        .iter()
        .find_map(|ev| match &ev.kind {
            EventKind::CapabilityResult {
                call_id,
                parts,
                is_error,
            } if call_id == cid => Some((*is_error, concat_parts_text(parts))),
            _ => None,
        })
        .ok_or_else(|| format!("missing {cid}"))
}

async fn setup_unrestricted_patch_fixture()
-> Result<(TestHarness, BotId), Box<dyn std::error::Error>> {
    let h = TestHarness::new();
    let missing_req = vec![proto::InterfaceRequirement {
        interface: proto::InterfaceContract::parse("missing-iface@1.0")?,
        operations: vec!["run".to_owned()],
    }];
    h.kernel.capabilities().register_group(
        CapabilityGroupMeta {
            name: "ext_ops_control".to_owned(),
            exposure: AgentExposure::Bot,
            interface: proto::InterfaceContract::parse("ops@1.0").ok(),
            claim: Some("Server self-administration".to_owned()),
            instructions: None,
            requires: Vec::new(),
        },
        vec![make_group_cap("om", "ok")],
    )?;
    h.kernel.capabilities().register_group(
        CapabilityGroupMeta {
            name: "ext_orphan_tool".to_owned(),
            exposure: AgentExposure::Bot,
            interface: None,
            claim: Some("Orphan tool needing offline companion".to_owned()),
            instructions: None,
            requires: missing_req.clone(),
        },
        vec![make_group_cap("run", "ok")],
    )?;
    let _ = h
        .kernel
        .skills()
        .put(SkillPutRequest {
            name: "needs-missing".to_owned(),
            description: "Needs offline iface".to_owned(),
            content: Some("# Needs Missing\nBody\n".to_owned()),
            files: Vec::new(),
            requires: missing_req,
        })
        .await?;

    let (session, _rx) = h.connect_channel("cli:pbunres", "cli", "tok-pbunres")?;
    send_text_frame(&h, &session, "pb-1", "spawn unrestricted").await?;
    h.oracle.push_step(
        "foreground",
        ScriptedStep::turn(call_turn(
            "sp_unrestricted",
            "spawn",
            json!({ "name": "generalist", "role": "Unrestricted helper" }),
        )),
    );
    h.oracle
        .push_step("foreground", ScriptedStep::turn(text_turn("spawned")));
    h.kernel.step().await?;

    let bot_id = h
        .kernel
        .bots()
        .roster_snapshot()
        .iter()
        .find(|b| b.name == "generalist")
        .map(|b| b.id.clone())
        .ok_or("missing generalist bot")?;
    Ok((h, bot_id))
}

#[tokio::test]
async fn patch_bot_scopes_prerequisites_on_unrestricted_bots_and_hints_empty_text() -> TestResult {
    let (h, unres_id) = setup_unrestricted_patch_fixture().await?;
    let (session, _rx) = h.connect_channel("cli:pbunres2", "cli", "tok-pbunres2")?;
    send_text_frame(&h, &session, "pb-2", "patch unrestricted bot").await?;
    h.oracle.push_step(
        "foreground",
        ScriptedStep::turn(AssistantTurn {
            parts: Vec::new(),
            reasoning: Vec::new(),
            calls: vec![
                CapabilityCall::new(
                    "pb_unres_ok",
                    "patch_bot",
                    json!({ "bot_id": unres_id.as_str(), "remove_groups": ["ext_ops_control"] }),
                ),
                CapabilityCall::new(
                    "pb_unres_bad_skill",
                    "patch_bot",
                    json!({ "bot_id": unres_id.as_str(), "add_skills": ["needs-missing"] }),
                ),
                CapabilityCall::new(
                    "pb_empty_text",
                    "patch_bot",
                    json!({ "bot_id": unres_id.as_str(), "role": "Updated", "text": "   " }),
                ),
            ],
        }),
    );
    h.oracle
        .push_step("foreground", ScriptedStep::turn(text_turn("patched")));
    h.kernel.step().await?;

    let fg_events = h.events.list_since(Timeline::Foreground, 0, 100).await?;
    let (e_ok, t_ok) = find_cap_result(&fg_events, "pb_unres_ok")?;
    assert!(
        !e_ok,
        "remove_groups on unrestricted Bot must succeed: {t_ok}"
    );
    let (e_bad, t_bad) = find_cap_result(&fg_events, "pb_unres_bad_skill")?;
    assert!(
        e_bad && t_bad.contains("[missing_prerequisite]") && t_bad.contains("needs-missing"),
        "explicit add_skills on unrestricted Bot must check prerequisites: {t_bad}"
    );
    let (e_empty, t_empty) = find_cap_result(&fg_events, "pb_empty_text")?;
    assert!(
        e_empty
            && t_empty.contains("patch a Bot without waking it")
            && !t_empty.contains("to spawn"),
        "patch_bot empty text error must give patch-specific hint: {t_empty}"
    );
    Ok(())
}
