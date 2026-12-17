// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Integration tests for Client-Ready Core Surface (Spec 0026):
//! `token.whoami`, unified `control.list` reflection, `timeline.{context,compact,surface,channels}`,
//! `event.{get,search}`, and stateless Ed25519-signed `blob.presign` tickets with live revocation.

use std::sync::Arc;

use async_trait::async_trait;
use kernel::bot::BotSender;
use kernel::gateway::{ControlContext, ControlNamespace, TokenPolicy};
use kernel::hook::{BeforeInferOutput, Hook, HookContext, HookMeta, HookPoint};
use kernel::store::{BlobStore, EventStore, NewEvent};
use proto::capability::AgentExposure;
use proto::control::{
    BlobDisposition, BlobPresignReceipt, ChannelLedgerSummary, ControlServiceSpec,
    ControlServiceSummary, EventGetResponse, EventSearchPage, TimelineCompactReceipt,
    TimelineContextSnapshot, TimelineSurfaceSnapshot, TokenWhoami,
};
use proto::event::{BlobData, EventKind, Part};
use proto::hook::{HookInput, HookOutput};
use proto::policy::{BotPolicy, BotPolicyLayer, PolicyRule};
use proto::runtime::StaticSlot;
use proto::{
    Actor, Bytes, ExtensionId, ExtensionPermissions, SourceId, SyscallScope, UpcallKind, Value,
};
use serde_json::json;
use tokio::sync::Notify;

use crate::TestResult;
use crate::harness::{ScriptedStep, TestHarness, send_text_frame, text_turn};

struct DummyControlNamespace;

#[async_trait]
impl ControlNamespace for DummyControlNamespace {
    async fn handle(
        &self,
        action: &str,
        _payload: Value,
        _ctx: ControlContext,
    ) -> kernel::Result<Value> {
        Ok(json!({ "action": action }))
    }
}

struct DummyBeforeInferHook;

#[async_trait]
impl Hook for DummyBeforeInferHook {
    async fn call(&self, _input: HookInput, _ctx: HookContext) -> kernel::Result<HookOutput> {
        Ok(HookOutput::BeforeInfer(BeforeInferOutput::default()))
    }
}

#[tokio::test]
async fn token_whoami_and_control_list_reflection_enforce_scope_and_keep_status_lean() -> TestResult
{
    let h = TestHarness::new();
    let gw = h.kernel.gateway();
    gw.init_ephemeral_identity(
        Some("Core Surface Test".to_owned()),
        None,
        vec!["http://127.0.0.1:8080".to_owned()],
    )
    .await?;
    let expected_mid = gw.machine_id();

    gw.set_memory_token(
        "tok-op",
        TokenPolicy::full(SourceId::new("cli:operator")?).with_label("Ops Laptop"),
    )?;
    let ext_id = ExtensionId::new("demo")?;
    let minimal_ext = ExtensionPermissions::minimal(ext_id);
    gw.set_memory_token("tok-ext-min", TokenPolicy::extension(minimal_ext.clone()))?;

    // 1. Both full operators and minimal extensions can introspect via `token.whoami`.
    let op_resp = h.control("tok-op", "token.whoami", json!({})).await;
    assert!(op_resp.ok, "operator whoami failed: {op_resp:?}");
    let op_who: TokenWhoami = serde_json::from_value(op_resp.payload)?;
    assert_eq!(op_who.source_id.as_str(), "cli:operator");
    assert_eq!(op_who.label.as_deref(), Some("Ops Laptop"));
    assert_eq!(op_who.extension, None);
    assert_eq!(op_who.machine_id, expected_mid);

    let ext_resp = h.control("tok-ext-min", "token.whoami", json!({})).await;
    assert!(ext_resp.ok, "minimal extension whoami failed: {ext_resp:?}");
    let ext_who: TokenWhoami = serde_json::from_value(ext_resp.payload)?;
    assert_eq!(ext_who.source_id.as_str(), "ext:demo");
    assert_eq!(ext_who.extension, Some(minimal_ext));
    assert_eq!(ext_who.machine_id, expected_mid);

    // 2. Register one host service (`host`) and one extension service (`demo`).
    gw.register_host_control_service(
        ControlServiceSpec::new("host").with_description("Host diagnostics"),
        Arc::new(DummyControlNamespace),
    )?;
    gw.register_control_service(
        ControlServiceSpec::new("demo").with_description("Demo extension"),
        Arc::new(DummyControlNamespace),
    )?;

    // `status.control_services` stays lean (only mounted runtime services + `ext`, no built-in catalog).
    let status_resp = h.control("tok-op", "status", json!({})).await;
    assert!(status_resp.ok);
    let status_svcs: Vec<ControlServiceSummary> =
        serde_json::from_value(status_resp.payload["control_services"].clone())?;
    assert!(status_svcs.iter().any(|s| s.namespace == "host"));
    assert!(status_svcs.iter().any(|s| s.namespace == "demo"));
    assert!(status_svcs.iter().any(|s| s.namespace == "ext"));
    assert!(
        !status_svcs.iter().any(|s| s.namespace == "timeline"),
        "status.control_services must remain lean without kernel built-in catalog"
    );

    // `control.list` default (`scope = all`) exposes kernel built-ins + host + extensions with schemas.
    let all_resp = h.control("tok-ext-min", "control.list", json!({})).await;
    assert!(all_resp.ok);
    let all_svcs: Vec<ControlServiceSummary> =
        serde_json::from_value(all_resp.payload["services"].clone())?;
    let timeline_svc = all_svcs
        .iter()
        .find(|s| s.namespace == "timeline")
        .ok_or("missing built-in timeline service")?;
    assert!(
        timeline_svc
            .actions
            .iter()
            .any(|a| a.name == "compact" && a.input_schema.is_some()),
        "timeline.compact must expose JSON input_schema"
    );
    assert!(all_svcs.iter().any(|s| s.namespace == "host"));
    assert!(all_svcs.iter().any(|s| s.namespace == "demo"));

    // `scope = kernel` includes built-ins + `ext` + host (`host`) and excludes `demo`.
    let kernel_resp = h
        .control("tok-op", "control.list", json!({ "scope": "kernel" }))
        .await;
    assert!(kernel_resp.ok);
    let kernel_svcs: Vec<ControlServiceSummary> =
        serde_json::from_value(kernel_resp.payload["services"].clone())?;
    assert!(kernel_svcs.iter().any(|s| s.namespace == "timeline"));
    assert!(kernel_svcs.iter().any(|s| s.namespace == "host"));
    assert!(kernel_svcs.iter().any(|s| s.namespace == "ext"));
    assert!(!kernel_svcs.iter().any(|s| s.namespace == "demo"));

    // `scope = extensions` returns only mounted extension services (`demo`).
    let ext_scope_resp = h
        .control("tok-op", "control.list", json!({ "scope": "extensions" }))
        .await;
    assert!(ext_scope_resp.ok);
    let ext_svcs: Vec<ControlServiceSummary> =
        serde_json::from_value(ext_scope_resp.payload["services"].clone())?;
    assert_eq!(ext_svcs.len(), 1);
    assert_eq!(ext_svcs[0].namespace, "demo");

    // Exact `namespace` filter narrows to one service.
    let ns_resp = h
        .control("tok-op", "control.list", json!({ "namespace": "token" }))
        .await;
    assert!(ns_resp.ok);
    let ns_svcs: Vec<ControlServiceSummary> =
        serde_json::from_value(ns_resp.payload["services"].clone())?;
    assert_eq!(ns_svcs.len(), 1);
    assert!(ns_svcs[0].actions.iter().any(|a| a.name == "whoami"));
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn timeline_context_compact_surface_and_channels_cover_foreground_and_bots() -> TestResult {
    let mut cfg = TestHarness::default_config();
    cfg.foreground_min_recent_groups = 1;
    cfg.bot.min_recent_steps = 1;
    let h = TestHarness::with_config(cfg);
    h.oracle.set_max_context_tokens(10_000);
    h.oracle.set_route_aliases(["smart", "fast"]);

    let gw = h.kernel.gateway();
    gw.set_memory_token("tok-op", TokenPolicy::full(SourceId::new("cli:op")?))?;
    let mut ro_perms = ExtensionPermissions::minimal(ExtensionId::new("viewer")?);
    ro_perms.syscalls.insert(SyscallScope::TimelineRead);
    gw.set_memory_token("tok-ro", TokenPolicy::extension(ro_perms))?;
    let minimal_perms = ExtensionPermissions::minimal(ExtensionId::new("plain")?);
    gw.set_memory_token("tok-plain", TokenPolicy::extension(minimal_perms))?;

    h.kernel
        .upsert_static_slot(StaticSlot {
            slot_id: "persona".to_owned(),
            content: "Be concise and deterministic.".to_owned(),
            exposure: AgentExposure::Both,
        })
        .await?;
    h.kernel.hooks().register(
        "test",
        HookMeta::new("mem.recall", HookPoint::BeforeInfer),
        Arc::new(DummyBeforeInferHook),
    )?;

    // Seed two Foreground turns so manual compaction has an archivable first turn.
    let (session, _rx) = h.connect_channel("cli:online", "cli", "tok-online")?;
    send_text_frame(&h, &session, "fg-1", "First turn topic: Rust microkernel").await?;
    h.oracle
        .push_step("foreground", ScriptedStep::turn(text_turn("ack 1")));
    h.kernel.step().await?;
    send_text_frame(&h, &session, "fg-2", "Second turn topic: Client surface").await?;
    h.oracle
        .push_step("foreground", ScriptedStep::turn(text_turn("ack 2")));
    h.kernel.step().await?;

    // Also persist an offline channel event and keep `cli:online` connected with events.
    let _ = h
        .events
        .append(NewEvent::channel(
            SourceId::new("feishu:offline_room")?,
            None,
            EventKind::User {
                parts: vec![Part::text("offline hello")],
            },
            None,
        ))
        .await?;
    let (_online_empty, _rx2) = h.connect_channel("cli:idle-peer", "cli", "tok-idle")?;

    // 1. `timeline.context` & `timeline.surface` on Foreground.
    let ctx_resp = h
        .control(
            "tok-ro",
            "timeline.context",
            json!({ "timeline": "foreground" }),
        )
        .await;
    assert!(ctx_resp.ok, "timeline.context failed: {ctx_resp:?}");
    let ctx_before: TimelineContextSnapshot = serde_json::from_value(ctx_resp.payload)?;
    assert_eq!(ctx_before.timeline, "foreground");
    assert!(ctx_before.estimated_tokens > 0);
    assert_eq!(ctx_before.max_context_tokens, Some(10_000));
    assert_eq!(ctx_before.compacted_through_id, 0);
    assert_eq!(ctx_before.compacted_summary, None);

    let surf_resp = h
        .control(
            "tok-op",
            "timeline.surface",
            json!({ "timeline": "foreground", "include_prompt": true }),
        )
        .await;
    assert!(surf_resp.ok);
    let fg_surf: TimelineSurfaceSnapshot = serde_json::from_value(surf_resp.payload)?;
    assert_eq!(fg_surf.actor, Actor::Foreground);
    assert!(fg_surf.capabilities.iter().any(|c| c.name == "send"));
    assert_eq!(fg_surf.hooks.len(), 1);
    assert_eq!(fg_surf.static_slots.len(), 1);
    assert_eq!(fg_surf.model_routes, vec!["fast", "smart"]);
    assert!(
        fg_surf
            .static_prompt
            .as_deref()
            .is_some_and(|p| p.contains("Be concise and deterministic.") && p.contains("`send`"))
    );

    // 2. Manual `timeline.compact` on Foreground passes custom `instructions` into compactor prompt;
    //    `tok-ro` (without `TimelineSubmit`) is rejected cleanly.
    verify_foreground_manual_compact(&h).await?;

    // 3. `timeline.channels` merges persisted offline channels + live online channels.
    verify_channels_directory(&h).await?;

    // 4. Bot `timeline.surface` respects `BotPolicy`, and `timeline.compact` enforces idle vs running vs closed.
    verify_bot_context_surface_and_compact(&h).await?;
    Ok(())
}

async fn verify_channels_directory(h: &TestHarness) -> TestResult {
    let denied_ch = h.control("tok-plain", "timeline.channels", json!({})).await;
    assert!(!denied_ch.ok);
    let ch_resp = h.control("tok-ro", "timeline.channels", json!({})).await;
    assert!(ch_resp.ok);
    let channels: Vec<ChannelLedgerSummary> =
        serde_json::from_value(ch_resp.payload["channels"].clone())?;
    let offline = channels
        .iter()
        .find(|c| c.source_id.as_str() == "feishu:offline_room")
        .ok_or("missing persisted offline channel")?;
    assert!(!offline.online);
    assert_eq!(offline.event_count, 1);
    let idle_online = channels
        .iter()
        .find(|c| c.source_id.as_str() == "cli:idle-peer")
        .ok_or("missing online-only channel")?;
    assert!(idle_online.online);
    assert_eq!(idle_online.event_count, 0);
    Ok(())
}

async fn verify_foreground_manual_compact(h: &TestHarness) -> TestResult {
    let denied_compact = h
        .control(
            "tok-ro",
            "timeline.compact",
            json!({ "timeline": "foreground", "keep_recent": 1 }),
        )
        .await;
    assert!(!denied_compact.ok);

    h.oracle.push_step(
        "generate:foreground",
        ScriptedStep::turn(text_turn("Compacted summary preserving Rust microkernel.")),
    );
    let compact_resp = h
        .control(
            "tok-op",
            "timeline.compact",
            json!({
                "timeline": "foreground",
                "keep_recent": 1,
                "instructions": "Preserve exact architectural keywords"
            }),
        )
        .await;
    assert!(compact_resp.ok, "timeline.compact failed: {compact_resp:?}");
    let receipt: TimelineCompactReceipt = serde_json::from_value(compact_resp.payload)?;
    assert!(receipt.compacted);
    assert!(receipt.compacted_through_id > 0);
    assert!(receipt.summary_bytes > 0);
    let comp_req = h
        .oracle
        .recorded_requests()
        .into_iter()
        .rev()
        .find(|r| r.is_generate)
        .ok_or("missing recorded compactor generate request")?;
    let comp_prompt = format!("{:?}", comp_req.items);
    assert!(
        comp_prompt.contains("Preserve exact architectural keywords"),
        "expected custom instructions in compactor prompt, got: {comp_prompt}"
    );

    let ctx_after: TimelineContextSnapshot = serde_json::from_value(
        h.control(
            "tok-op",
            "timeline.context",
            json!({ "timeline": "foreground", "include_summary": true }),
        )
        .await
        .payload,
    )?;
    assert_eq!(ctx_after.compacted_through_id, receipt.compacted_through_id);
    assert_eq!(
        ctx_after.compacted_summary.as_deref(),
        Some("Compacted summary preserving Rust microkernel.")
    );
    Ok(())
}

async fn verify_bot_context_surface_and_compact(h: &TestHarness) -> TestResult {
    let mut policy = BotPolicy::default();
    policy.layers.insert(
        "privacy".to_owned(),
        BotPolicyLayer {
            static_slots: Some(PolicyRule::deny_all()),
            ..BotPolicyLayer::default()
        },
    );
    h.oracle
        .push_step("bot", ScriptedStep::turn(text_turn("bot step 1 done")));
    let bot = h
        .kernel
        .bots()
        .spawn(
            &BotSender::foreground(),
            proto::control::BotSpawnRequest::new("specialist", "Inspect tests")
                .with_policy(policy)
                .with_parts(vec![Part::text("first bot task")]),
        )
        .await?;
    h.wait_until_bots_idle().await;
    let bot_tl = format!("bot:{}", bot.id);

    // Policy stripped static slots on Bot surface while keeping Foreground intact.
    let bot_surf: TimelineSurfaceSnapshot = serde_json::from_value(
        h.control("tok-op", "timeline.surface", json!({ "timeline": bot_tl }))
            .await
            .payload,
    )?;
    assert_eq!(bot_surf.static_slots.len(), 0);
    assert_eq!(bot_surf.bot_claims.len(), 0);

    // Add a second completed step so idle Bot compaction folds step 1.
    h.oracle
        .push_step("bot", ScriptedStep::turn(text_turn("bot step 2 done")));
    h.kernel
        .bots()
        .talk(
            &BotSender::foreground(),
            &bot.id,
            vec![Part::text("second bot task")],
            proto::event::Priority::Normal,
            None,
        )
        .await?;
    h.wait_until_bots_idle().await;

    h.oracle.push_step(
        "generate:bot",
        ScriptedStep::turn(text_turn("Bot compacted summary.")),
    );
    let bot_comp_resp = h
        .control(
            "tok-op",
            "timeline.compact",
            json!({ "timeline": bot_tl, "keep_recent": 1, "instructions": "keep bot task 1" }),
        )
        .await;
    assert!(bot_comp_resp.ok, "bot compact failed: {bot_comp_resp:?}");
    let bot_receipt: TimelineCompactReceipt = serde_json::from_value(bot_comp_resp.payload)?;
    assert!(bot_receipt.compacted);

    // Running Bot rejects `timeline.compact` with `store_conflict`.
    let started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    h.oracle.push_step(
        "bot",
        ScriptedStep::Gated {
            started: Some(Arc::clone(&started)),
            release: Arc::clone(&release),
            turn: text_turn("released"),
        },
    );
    h.kernel
        .bots()
        .talk(
            &BotSender::foreground(),
            &bot.id,
            vec![Part::text("hold running")],
            proto::event::Priority::Normal,
            None,
        )
        .await?;
    started.notified().await;
    let busy_resp = h
        .control("tok-op", "timeline.compact", json!({ "timeline": bot_tl }))
        .await;
    assert!(!busy_resp.ok);
    assert_eq!(busy_resp.payload["code"].as_str(), Some("store_conflict"));
    release.notify_one();
    h.wait_until_bots_idle().await;

    // Closed Bot rejects `timeline.compact` with `bot_closed`.
    h.kernel.bots().close(&bot.id).await?;
    let closed_resp = h
        .control("tok-op", "timeline.compact", json!({ "timeline": bot_tl }))
        .await;
    assert!(!closed_resp.ok);
    assert_eq!(closed_resp.payload["code"].as_str(), Some("bot_closed"));
    Ok(())
}

#[tokio::test]
async fn event_get_event_search_and_blob_presign_enforce_boundaries_and_live_revocation()
-> TestResult {
    let h = TestHarness::new();
    let gw = h.kernel.gateway();
    gw.init_ephemeral_identity(None, None, vec![]).await?;
    gw.set_memory_token("tok-op", TokenPolicy::full(SourceId::new("cli:op")?))?;

    let mut no_storage = ExtensionPermissions::minimal(ExtensionId::new("nostor")?);
    no_storage.upcalls.insert(UpcallKind::Capability);
    gw.set_memory_token("tok-nostor", TokenPolicy::extension(no_storage))?;

    // Interleave Foreground and Channel events so Foreground IDs are sparse (e.g. 1, 3, 5, 7).
    let fg_ids = seed_sparse_foreground_events(&h).await?;

    // 1. `event.get` fetches exact target + symmetric `around` neighborhood across sparse IDs.
    let get_resp = h
        .control(
            "tok-op",
            "event.get",
            json!({ "timeline": "foreground", "event_id": fg_ids[1], "around": 1 }),
        )
        .await;
    assert!(get_resp.ok, "event.get failed: {get_resp:?}");
    let got: EventGetResponse = serde_json::from_value(get_resp.payload)?;
    assert_eq!(got.event.as_ref().map(|e| e.id), Some(fg_ids[1]));
    let ctx_ids: Vec<u64> = got.context.iter().map(|e| e.id).collect();
    assert_eq!(ctx_ids, vec![fg_ids[0], fg_ids[1], fg_ids[2]]);

    // 2. `event.search` filters by keyword, kinds, and `before_id` cursor with `has_more`.
    let search_resp = h
        .control(
            "tok-op",
            "event.search",
            json!({
                "timeline": "foreground",
                "query": "DEPLOY",
                "kinds": ["user"],
                "limit": 1
            }),
        )
        .await;
    assert!(search_resp.ok);
    let page1: EventSearchPage = serde_json::from_value(search_resp.payload)?;
    assert_eq!(page1.events.len(), 1);
    assert_eq!(page1.events[0].id, fg_ids[3]);
    assert!(page1.has_more);

    let page2: EventSearchPage = serde_json::from_value(
        h.control(
            "tok-op",
            "event.search",
            json!({
                "timeline": "foreground",
                "query": "deploy",
                "before_id": page1.events[0].id,
                "limit": 5
            }),
        )
        .await
        .payload,
    )?;
    assert_eq!(page2.events.len(), 1);
    assert_eq!(page2.events[0].id, fg_ids[1]);
    assert!(!page2.has_more);

    // Unauthorized extension without `TimelineRead` is blocked on `event.get` & `event.search`.
    let denied_get = h
        .control(
            "tok-nostor",
            "event.get",
            json!({ "timeline": "foreground", "event_id": fg_ids[0] }),
        )
        .await;
    let denied_search = h
        .control(
            "tok-nostor",
            "event.search",
            json!({ "timeline": "foreground", "query": "deploy" }),
        )
        .await;
    assert!(!denied_get.ok && !denied_search.ok);

    // 3. `blob.presign` validates TTL, existence, Storage scope, expiry cap, and live revocation.
    verify_blob_presign_and_revocation(&h).await
}

async fn seed_sparse_foreground_events(
    h: &TestHarness,
) -> Result<Vec<u64>, Box<dyn std::error::Error>> {
    let mut fg_ids = Vec::new();
    for (idx, text) in ["alpha init", "beta deploy", "gamma alert", "delta deploy"]
        .into_iter()
        .enumerate()
    {
        h.clock.advance_ms(1_000);
        let ev = h
            .events
            .append(NewEvent::foreground(
                None,
                EventKind::User {
                    parts: vec![Part::text(text)],
                },
                false,
            ))
            .await?
            .into_event();
        fg_ids.push(ev.id);
        let _ = h
            .events
            .append(NewEvent::channel(
                SourceId::new("cli:gap")?,
                None,
                EventKind::User {
                    parts: vec![Part::text(format!("noise {idx}"))],
                },
                None,
            ))
            .await?;
    }
    Ok(fg_ids)
}

async fn verify_blob_presign_and_revocation(h: &TestHarness) -> TestResult {
    let gw = h.kernel.gateway();
    let blob_id = h
        .blobs
        .put(BlobData::new(
            "text/plain",
            Some("hello.txt".to_owned()),
            Bytes::from_static(b"signed media bytes"),
        ))
        .await?;
    assert!(
        !h.control(
            "tok-nostor",
            "blob.presign",
            json!({ "id": blob_id.as_str() }),
        )
        .await
        .ok
    );
    for bad_ttl in [0_u64, 301_u64] {
        assert!(
            !h.control(
                "tok-op",
                "blob.presign",
                json!({ "id": blob_id.as_str(), "ttl_secs": bad_ttl }),
            )
            .await
            .ok
        );
    }

    // Create a persisted short-lived token (20s TTL) and mint a 120s presign -> capped at token expiry!
    let created_resp = h
        .control(
            "tok-op",
            "token.create",
            json!({
                "source_id": "cli:ephemeral",
                "planes": { "data": true, "control": true, "extension": false },
                "ttl_secs": 20
            }),
        )
        .await;
    assert!(created_resp.ok);
    let eph_token = created_resp.payload["token"]
        .as_str()
        .ok_or("missing created token")?
        .to_owned();
    let eph_id = created_resp.payload["summary"]["id"]
        .as_str()
        .ok_or("missing created token id")?
        .to_owned();
    let eph_expires_at = created_resp.payload["summary"]["expires_at"]
        .as_i64()
        .ok_or("missing created token expires_at")?;

    let presign_resp = h
        .control(
            &eph_token,
            "blob.presign",
            json!({
                "id": blob_id.as_str(),
                "ttl_secs": 120,
                "disposition": "attachment"
            }),
        )
        .await;
    assert!(presign_resp.ok, "blob.presign failed: {presign_resp:?}");
    let receipt: BlobPresignReceipt = serde_json::from_value(presign_resp.payload)?;
    assert_eq!(receipt.disposition, BlobDisposition::Attachment);
    assert!(
        receipt.expires_at_ms <= eph_expires_at,
        "ticket expiry {} must not exceed issuing token expiry {}",
        receipt.expires_at_ms,
        eph_expires_at
    );

    // Valid verification succeeds; wrong blob_id or tampered signature fails immediately.
    let (_grant, disposition) = gw.verify_blob_ticket(&receipt.ticket, &blob_id)?;
    assert_eq!(disposition, BlobDisposition::Attachment);
    let other_blob = h
        .blobs
        .put(BlobData::new(
            "text/plain",
            None,
            Bytes::from_static(b"other blob"),
        ))
        .await?;
    assert!(gw.verify_blob_ticket(&receipt.ticket, &other_blob).is_err());
    let mut tampered = receipt.ticket.clone();
    tampered.push('A');
    assert!(gw.verify_blob_ticket(&tampered, &blob_id).is_err());

    // Revoking issuing token kills the previously signed ticket immediately!
    let revoke_resp = h
        .control("tok-op", "token.revoke", json!({ "id": eph_id }))
        .await;
    assert!(revoke_resp.ok);
    assert!(
        gw.verify_blob_ticket(&receipt.ticket, &blob_id).is_err(),
        "revoking issuing token must invalidate active presigned blob ticket immediately"
    );
    Ok(())
}
