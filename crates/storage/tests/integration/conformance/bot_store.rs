// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Backend-agnostic conformance suite for [`BotStore`].

use std::collections::BTreeMap;
use std::sync::Arc;

use kernel::KernelError;
use kernel::store::{
    BotAnchor, BotPatch, BotPolicy, BotPolicyPatch, BotQuery, BotRecord, BotStatus, BotStore,
};
use kernel::telemetry::{Usage, UsageSummary};
use proto::event::Part;
use proto::identity::FieldPatch;
use proto::policy::{
    BotPolicyLayer, CapabilitySelector, HookSelector, MOUNT_POLICY_LAYER, PolicyRule, SlotSelector,
};
use proto::{BotId, SourceId};
use tokio::task::JoinSet;

use crate::TestResult;

pub(crate) async fn run(store: Arc<dyn BotStore>) -> TestResult {
    verify_lifecycle_and_monotonic_mutations(&store).await?;
    verify_patch_and_roster_policy(&store).await?;
    verify_roster_and_keyset_pagination(&store).await?;
    verify_concurrent_usage_accumulation(&store).await?;
    verify_labels_crud_limits_and_and_query(&store).await?;
    verify_atomic_status_note_cas(&store).await?;
    Ok(())
}

fn sample_bot(
    id: &str,
    name: &str,
    role: &str,
    status: BotStatus,
    ts: i64,
) -> Result<BotRecord, proto::IdError> {
    Ok(BotRecord {
        id: BotId::new(id)?,
        owner: None,
        name: name.to_owned(),
        role: role.to_owned(),
        instructions: Some("Be concise.".to_owned()),
        policy: BotPolicy::default(),
        model: None,
        reasoning_effort: None,
        labels: BTreeMap::new(),
        status,
        status_note: None,
        compacted_through_id: 0,
        compacted_summary: None,
        anchor: None,
        total_usage: UsageSummary::default(),
        created_at: ts,
        updated_at: ts,
    })
}

fn sample_usage(input: u64, output: u64, cost: Option<f64>) -> Usage {
    Usage {
        model: "bot-m".to_owned(),
        vendor: "test".to_owned(),
        input_tokens: input,
        cached_read_tokens: 2,
        cached_write_tokens: 1,
        output_tokens: output,
        reasoning_tokens: 3,
        cost_usd: cost,
        ttft_ms: Some(10),
        latency_ms: 40,
    }
}

async fn verify_lifecycle_and_monotonic_mutations(store: &Arc<dyn BotStore>) -> TestResult {
    let missing = BotId::new("bot_missing")?;
    assert!(store.get(&missing).await?.is_none());
    assert!(matches!(
        store
            .update_status(&missing, BotStatus::Running, None, 100)
            .await,
        Err(KernelError::BotNotFound(_))
    ));
    assert!(matches!(
        store.update_compaction(&missing, 5, "sum", 100).await,
        Err(KernelError::BotNotFound(_))
    ));

    let rec = sample_bot("bot_life", "analyst", "PDF parser", BotStatus::Idle, 100)?;
    store.create(&rec).await?;
    let dup_err = store
        .create(&rec)
        .await
        .err()
        .ok_or("expected conflict on duplicate bot create")?;
    assert_eq!(dup_err.code(), "store_conflict");

    // Status + note update, preserving note when `None`.
    store
        .update_status(&rec.id, BotStatus::Running, Some("scanning Q4"), 150)
        .await?;
    store
        .update_status(&rec.id, BotStatus::Idle, None, 120)
        .await?;
    let after = store.get(&rec.id).await?.ok_or("missing bot")?;
    assert_eq!(after.status, BotStatus::Idle);
    assert_eq!(after.status_note.as_deref(), Some("scanning Q4"));
    assert_eq!(after.updated_at, 150);

    // Monotonic anchor ignores stale event_id without regressing `updated_at`.
    let anchor_10 = BotAnchor {
        event_id: 10,
        parts: vec![Part::text("newer")],
    };
    let anchor_5 = BotAnchor {
        event_id: 5,
        parts: vec![Part::text("stale")],
    };
    store.update_anchor(&rec.id, &anchor_10, 200).await?;
    store.update_anchor(&rec.id, &anchor_5, 999).await?;
    let anchored = store.get(&rec.id).await?.ok_or("missing bot")?;
    assert_eq!(anchored.anchor, Some(anchor_10));
    assert_eq!(anchored.updated_at, 200);

    // Strict monotonic compaction.
    assert!(store.update_compaction(&rec.id, 12, "sum-12", 250).await?);
    assert!(!store.update_compaction(&rec.id, 12, "dup-12", 300).await?);
    assert!(!store.update_compaction(&rec.id, 8, "old-8", 350).await?);
    let compacted = store.get(&rec.id).await?.ok_or("missing bot")?;
    assert_eq!(compacted.compacted_through_id, 12);
    assert_eq!(compacted.compacted_summary.as_deref(), Some("sum-12"));

    // Closed archival guard: idempotent re-close allowed, resurrection rejected.
    store
        .update_status(&rec.id, BotStatus::Closed, Some("archived"), 400)
        .await?;
    store
        .update_status(&rec.id, BotStatus::Closed, None, 410)
        .await?;
    assert!(matches!(
        store
            .update_status(&rec.id, BotStatus::Running, None, 420)
            .await,
        Err(KernelError::BotClosed(_))
    ));
    assert!(matches!(
        store
            .patch(
                &rec.id,
                &BotPatch {
                    name: Some("revived".to_owned()),
                    ..BotPatch::default()
                },
                430,
            )
            .await,
        Err(KernelError::BotClosed(_))
    ));
    assert!(matches!(
        store.update_compaction(&rec.id, 99, "late-sum", 440).await,
        Err(KernelError::BotClosed(_))
    ));
    Ok(())
}

fn scoped_avatar_record(owner: &SourceId) -> Result<BotRecord, proto::IdError> {
    let mut rec = sample_bot("b_scoped", "ext-bob", "Peer avatar", BotStatus::Idle, 450)?;
    rec.owner = Some(owner.clone());
    rec.policy.in_roster = false;
    rec.policy.layers.insert(
        "privacy".to_owned(),
        BotPolicyLayer {
            capabilities: Some(PolicyRule::AllowOnly {
                allow: vec![CapabilitySelector::Tool(
                    "ext_mcp_cal__free_slots".to_owned(),
                )],
                deny: Vec::new(),
            }),
            before_infer_hooks: Some(PolicyRule::AllowOnly {
                allow: vec![HookSelector::Owner("ext:memory".to_owned())],
                deny: Vec::new(),
            }),
            static_slots: Some(PolicyRule::AllowOnly {
                allow: vec![SlotSelector::Slot("public_bio".to_owned())],
                deny: Vec::new(),
            }),
            skills: Some(PolicyRule::allow_skills(["public-skill"])),
        },
    );
    Ok(rec)
}

#[allow(clippy::too_many_lines)]
async fn verify_patch_and_roster_policy(store: &Arc<dyn BotStore>) -> TestResult {
    let avatar_owner = SourceId::new("ext:avatar")?;
    let rec = scoped_avatar_record(&avatar_owner)?;
    store.create(&rec).await?;

    // Non-roster bot must NOT appear in `list_roster`, but MUST appear in `query(in_roster = false)`
    // and `query(owner = Some("ext:avatar"))` while being excluded from another owner filter.
    let roster_before = store.list_roster(64).await?;
    assert!(roster_before.iter().all(|b| b.id != rec.id));
    let non_roster_page = store
        .query(&BotQuery {
            owner: Some(avatar_owner.clone()),
            in_roster: Some(false),
            limit: 10,
            ..BotQuery::default()
        })
        .await?;
    assert_eq!(non_roster_page.items.len(), 1);
    assert_eq!(non_roster_page.items[0].id, rec.id);
    assert_eq!(non_roster_page.items[0].owner.as_ref(), Some(&avatar_owner));

    let other_owner_page = store
        .query(&BotQuery {
            owner: Some(SourceId::new("ext:other")?),
            limit: 10,
            ..BotQuery::default()
        })
        .await?;
    assert!(
        other_owner_page.items.is_empty(),
        "unexpected cross-owner match: {:?}",
        other_owner_page.items
    );

    // Patch name/role/instructions and add a sibling `mount` layer without disturbing `privacy`.
    let mut layers = BTreeMap::new();
    layers.insert(
        MOUNT_POLICY_LAYER.to_owned(),
        Some(BotPolicyLayer::mount_groups(["ext_mcp_cal"])),
    );
    let patched = store
        .patch(
            &rec.id,
            &BotPatch {
                name: Some("ext-bob-v2".to_owned()),
                role: Some("Peer scheduler".to_owned()),
                instructions: FieldPatch::Clear,
                policy: Some(BotPolicyPatch {
                    layers,
                    in_roster: Some(true),
                }),
                model: FieldPatch::Set("smart".to_owned()),
                reasoning_effort: FieldPatch::Set(proto::ReasoningEffort::High),
                labels: BTreeMap::from([("project".to_owned(), Some("alpha".to_owned()))]),
            },
            460,
        )
        .await?;
    assert_eq!(patched.owner.as_ref(), Some(&avatar_owner));
    assert_eq!(patched.name, "ext-bob-v2");
    assert_eq!(patched.role, "Peer scheduler");
    assert_eq!(patched.instructions, None);
    assert_eq!(patched.model.as_deref(), Some("smart"));
    assert_eq!(patched.reasoning_effort, Some(proto::ReasoningEffort::High));
    assert!(patched.policy.in_roster);
    assert!(patched.policy.layers.contains_key("privacy"));
    assert!(patched.policy.layers.contains_key(MOUNT_POLICY_LAYER));
    assert!(patched.policy.allows_before_infer_hook("ext:memory", "rag"));
    assert!(!patched.policy.allows_before_infer_hook("ext:diary", "rag"));
    assert!(patched.policy.allows_static_slot("public_bio"));
    assert!(!patched.policy.allows_static_slot("persona"));
    assert!(patched.policy.allows_skill("public-skill", None));
    assert!(!patched.policy.allows_skill("private-skill", None));
    assert_eq!(patched.updated_at, 460);

    // Now visible in roster after patching `in_roster = true`; verify BotSummary projects
    // `CustomPolicy` when a sibling `"privacy"` layer restricts capabilities/skills.
    let roster_mid = store.list_roster(64).await?;
    let roster_entry = roster_mid
        .iter()
        .find(|b| b.id == rec.id)
        .ok_or("patched bot missing from roster")?;
    assert_eq!(
        roster_entry.mounted_groups,
        proto::MountedScope::CustomPolicy
    );
    assert_eq!(
        roster_entry.mounted_skills,
        proto::MountedScope::CustomPolicy
    );
    let mut rm_layers = BTreeMap::new();
    rm_layers.insert(MOUNT_POLICY_LAYER.to_owned(), None);
    let cleaned = store
        .patch(
            &rec.id,
            &BotPatch {
                policy: Some(BotPolicyPatch {
                    layers: rm_layers,
                    in_roster: Some(false),
                }),
                ..BotPatch::default()
            },
            470,
        )
        .await?;
    assert!(!cleaned.policy.layers.contains_key(MOUNT_POLICY_LAYER));
    assert!(cleaned.policy.layers.contains_key("privacy"));
    assert!(!cleaned.policy.in_roster);
    Ok(())
}

async fn verify_roster_and_keyset_pagination(store: &Arc<dyn BotStore>) -> TestResult {
    let mut b_02 = sample_bot("b_02", "beta-idle", "Data helper", BotStatus::Idle, 900)?;
    b_02.policy.layers.insert(
        MOUNT_POLICY_LAYER.to_owned(),
        BotPolicyLayer::mount_groups(["ext_todo_todo"]),
    );
    let bots = [
        sample_bot(
            "b_01",
            "alpha-run",
            "Rust 编译检查",
            BotStatus::Running,
            500,
        )?,
        b_02,
        sample_bot("b_03", "gamma-run", "Live watcher", BotStatus::Running, 600)?,
        sample_bot("b_04", "delta-tie", "Tie breaker A", BotStatus::Idle, 700)?,
        sample_bot(
            "b_05",
            "epsilon-tie",
            "Tie breaker B",
            BotStatus::Failed,
            700,
        )?,
        sample_bot("b_06", "zeta-closed", "Retired bot", BotStatus::Closed, 950)?,
    ];
    for bot in &bots {
        store.create(bot).await?;
    }

    let roster_check = store.list_roster(64).await?;
    let b02_summary = roster_check
        .iter()
        .find(|b| b.id.as_str() == "b_02")
        .ok_or("missing b_02 in roster")?;
    assert_eq!(
        b02_summary.mounted_groups,
        proto::MountedScope::AllowList(vec!["ext_todo_todo".to_owned()])
    );
    assert_eq!(b02_summary.mounted_skills, proto::MountedScope::All);

    // Roster excludes Closed, ranks Running strictly ahead of Idle/Failed, then (updated_at DESC, id DESC).
    let zero_roster = store.list_roster(0).await?;
    assert!(
        zero_roster.is_empty(),
        "expected empty roster for limit 0: {zero_roster:?}"
    );
    let roster = store.list_roster(4).await?;
    assert_eq!(
        roster.iter().map(|b| b.id.as_str()).collect::<Vec<_>>(),
        vec!["b_03", "b_01", "b_02", "b_05"]
    );

    // `query` with limit == 0 returns empty page with no cursor.
    let empty = store
        .query(&BotQuery {
            limit: 0,
            ..BotQuery::default()
        })
        .await?;
    assert!(
        empty.items.is_empty(),
        "expected empty query page for limit 0: {:?}",
        empty.items
    );
    assert!(empty.next_cursor.is_none());

    // Unicode + case-insensitive keyword filter.
    let kw_page = store
        .query(&BotQuery {
            keyword: Some("编译".to_owned()),
            limit: 10,
            ..BotQuery::default()
        })
        .await?;
    assert_eq!(kw_page.items.len(), 1);
    assert_eq!(kw_page.items[0].id.as_str(), "b_01");

    // Exhaustive keyset pagination across all statuses (including Closed) with page size 2.
    let mut cursor = None;
    let mut collected = Vec::new();
    loop {
        let page = store
            .query(&BotQuery {
                cursor,
                limit: 2,
                ..BotQuery::default()
            })
            .await?;
        collected.extend(page.items.into_iter().map(|b| b.id.as_str().to_owned()));
        if page.next_cursor.is_none() {
            break;
        }
        cursor = page.next_cursor;
    }
    assert_eq!(
        collected,
        vec![
            "b_06", "b_02", "b_05", "b_04", "b_03", "b_01", "b_scoped", "bot_life"
        ]
    );
    Ok(())
}

async fn verify_concurrent_usage_accumulation(store: &Arc<dyn BotStore>) -> TestResult {
    let rec = sample_bot("b_usage", "meter", "Metered bot", BotStatus::Running, 1000)?;
    store.create(&rec).await?;

    let mut set = JoinSet::new();
    for idx in 0..10_u64 {
        let store = Arc::clone(store);
        let id = rec.id.clone();
        set.spawn(async move {
            let cost = if idx == 0 { Some(f64::NAN) } else { Some(0.5) };
            store
                .record_usage(
                    &id,
                    &sample_usage(10, 5, cost),
                    1000 + i64::try_from(idx).unwrap_or(0),
                )
                .await
        });
    }
    while let Some(joined) = set.join_next().await {
        joined??;
    }

    let final_rec = store.get(&rec.id).await?.ok_or("missing metered bot")?;
    assert_eq!(final_rec.total_usage.calls, 10);
    assert_eq!(final_rec.total_usage.input_tokens, 100);
    assert_eq!(final_rec.total_usage.output_tokens, 50);
    assert!((final_rec.total_usage.cost_usd - 4.5).abs() < 1e-9);
    Ok(())
}

async fn verify_labels_crud_limits_and_and_query(store: &Arc<dyn BotStore>) -> TestResult {
    let mut b1 = sample_bot("b_lbl_1", "lbl-1", "Label bot 1", BotStatus::Idle, 2000)?;
    b1.labels.insert("project".to_owned(), "helios".to_owned());
    b1.labels.insert("env".to_owned(), "prod".to_owned());
    let mut b2 = sample_bot("b_lbl_2", "lbl-2", "Label bot 2", BotStatus::Idle, 2001)?;
    b2.labels.insert("project".to_owned(), "helios".to_owned());
    b2.labels.insert("env".to_owned(), "staging".to_owned());
    store.create(&b1).await?;
    store.create(&b2).await?;

    // Single-label query matches both in `(updated_at DESC, id DESC)` order.
    let helios_page = store
        .query(&BotQuery {
            labels: BTreeMap::from([("project".to_owned(), "helios".to_owned())]),
            limit: 10,
            ..BotQuery::default()
        })
        .await?;
    let helios_ids: Vec<&str> = helios_page.items.iter().map(|b| b.id.as_str()).collect();
    assert_eq!(helios_ids, vec!["b_lbl_2", "b_lbl_1"]);
    assert_eq!(
        helios_page.items[0].labels.get("env").map(String::as_str),
        Some("staging")
    );

    // Multi-label AND query narrows strictly to `b_lbl_1`.
    let helios_prod_page = store
        .query(&BotQuery {
            labels: BTreeMap::from([
                ("project".to_owned(), "helios".to_owned()),
                ("env".to_owned(), "prod".to_owned()),
            ]),
            limit: 10,
            ..BotQuery::default()
        })
        .await?;
    assert_eq!(helios_prod_page.items.len(), 1);
    assert_eq!(helios_prod_page.items[0].id.as_str(), "b_lbl_1");

    // Patching upserts one key and removes `"env"` from both JSON and `bot_labels` index.
    let patched = store
        .patch(
            &b1.id,
            &BotPatch {
                labels: BTreeMap::from([
                    ("env".to_owned(), None),
                    ("tier".to_owned(), Some("gold".to_owned())),
                ]),
                ..BotPatch::default()
            },
            2010,
        )
        .await?;
    assert!(!patched.labels.contains_key("env"));
    assert_eq!(patched.labels.get("tier").map(String::as_str), Some("gold"));

    let after_del = store
        .query(&BotQuery {
            labels: BTreeMap::from([("env".to_owned(), "prod".to_owned())]),
            limit: 10,
            ..BotQuery::default()
        })
        .await?;
    assert!(
        after_del.items.is_empty(),
        "deleted label must no longer match bot_labels index"
    );

    // Exceeding MAX_BOT_LABELS (32) fails cleanly without partially mutating stored labels.
    let overflow: BTreeMap<String, Option<String>> = (0..proto::store::MAX_BOT_LABELS)
        .map(|i| (format!("k{i}"), Some("v".to_owned())))
        .collect();
    let err = store
        .patch(
            &b1.id,
            &BotPatch {
                labels: overflow,
                ..BotPatch::default()
            },
            2020,
        )
        .await
        .err()
        .ok_or("expected MAX_BOT_LABELS overflow rejection")?;
    assert_eq!(err.code(), "invalid_argument");
    let intact = store.get(&b1.id).await?.ok_or("missing b1")?;
    assert_eq!(intact.labels.len(), 2);
    Ok(())
}

async fn verify_atomic_status_note_cas(store: &Arc<dyn BotStore>) -> TestResult {
    let missing = BotId::new("b_cas_missing")?;
    assert!(
        !store
            .update_status_note(&missing, BotStatus::Idle, "old", "new")
            .await?
    );

    let bot = sample_bot("b_cas_1", "CasBot", "CAS verifier", BotStatus::Idle, 3000)?;
    store.create(&bot).await?;
    store
        .update_status(&bot.id, BotStatus::Idle, Some("truncated..."), 3050)
        .await?;

    // Status mismatch and expected_note mismatch both reject without mutating the record.
    assert!(
        !store
            .update_status_note(&bot.id, BotStatus::Running, "truncated...", "refined")
            .await?
    );
    assert!(
        !store
            .update_status_note(&bot.id, BotStatus::Idle, "different...", "refined")
            .await?
    );
    let unchanged = store.get(&bot.id).await?.ok_or("missing b_cas_1")?;
    assert_eq!(unchanged.status_note.as_deref(), Some("truncated..."));
    assert_eq!(unchanged.updated_at, 3050);

    // Exact (status, expected_note) match updates status_note without bumping updated_at.
    assert!(
        store
            .update_status_note(&bot.id, BotStatus::Idle, "truncated...", "Refined summary.")
            .await?
    );
    let refined = store.get(&bot.id).await?.ok_or("missing b_cas_1")?;
    assert_eq!(refined.status, BotStatus::Idle);
    assert_eq!(refined.status_note.as_deref(), Some("Refined summary."));
    assert_eq!(
        refined.updated_at, 3050,
        "async status_note refinement must not perturb roster updated_at ordering"
    );

    // Subsequent stale CAS with the original fallback note rejects cleanly.
    assert!(
        !store
            .update_status_note(&bot.id, BotStatus::Idle, "truncated...", "Stale rewrite")
            .await?
    );

    // Closed Bots cannot be mutated or resurrected via update_status_note or update_compaction.
    store
        .update_status(&bot.id, BotStatus::Closed, None, 3100)
        .await?;
    assert!(
        !store
            .update_status_note(&bot.id, BotStatus::Idle, "Refined summary.", "Resurrect")
            .await?
    );
    let compact_err = store
        .update_compaction(&bot.id, 99, "stale compaction", 3200)
        .await
        .err()
        .ok_or("expected BotClosed error on update_compaction for closed Bot")?;
    assert_eq!(compact_err.code(), "bot_closed");
    let closed = store.get(&bot.id).await?.ok_or("missing closed b_cas_1")?;
    assert_eq!(closed.status, BotStatus::Closed);
    assert_eq!(closed.status_note.as_deref(), Some("Refined summary."));
    assert_eq!(closed.compacted_through_id, 0);
    assert_eq!(closed.compacted_summary, None);
    Ok(())
}
