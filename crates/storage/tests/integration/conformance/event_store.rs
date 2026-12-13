// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Backend-agnostic conformance suite for [`EventStore`].

use std::sync::Arc;

use kernel::ManualClock;
use kernel::store::{
    AppendOutcome, EventSearchFilter, EventStore, ForegroundCommitFootprint,
    ForegroundCommitOutcome, ForegroundHead, NewEvent, Timeline,
};
use proto::capability::CapabilityCall;
use proto::event::{AssistantTurn, EventKind, Part, Source};
use proto::{BotId, SourceId};
use serde_json::json;
use tokio::task::JoinSet;

use crate::TestResult;

pub(crate) async fn run(store: Arc<dyn EventStore>, clock: Arc<ManualClock>) -> TestResult {
    assert_eq!(store.foreground_head().await?, ForegroundHead::default());
    verify_isolation_and_queries(&store, &clock).await?;
    verify_idempotency_and_concurrency(&store).await?;
    verify_reply_to_persistence(&store).await?;
    verify_exposed_idempotency_keys(&store).await?;
    verify_search_and_list_channels(&store, &clock).await?;
    verify_foreground_commit_ledger(&store).await?;
    Ok(())
}

fn user_text(text: &str) -> EventKind {
    EventKind::User {
        parts: vec![Part::text(text)],
    }
}

async fn seed_timelines(
    store: &Arc<dyn EventStore>,
    clock: &Arc<ManualClock>,
    bot_a: &BotId,
    ch_1: &SourceId,
) -> TestResult {
    let e1 = store
        .append(NewEvent::foreground(None, user_text("fg-1"), false))
        .await?;
    clock.advance_ms(50);
    let e2 = store
        .append(NewEvent::bot(
            bot_a.clone(),
            None,
            user_text("bot-a-1"),
            false,
        ))
        .await?;
    clock.advance_ms(50);
    let e3 = store
        .append(NewEvent::channel(
            ch_1.clone(),
            None,
            user_text("ch-1-1"),
            None,
        ))
        .await?;
    let e4 = store
        .append(NewEvent::foreground(None, user_text("fg-2"), true))
        .await?;
    let e5 = store
        .append(NewEvent::foreground(None, user_text("fg-3"), false))
        .await?;

    // Strict global monotonic IDs starting at 1 and clock stamping.
    assert!(!e1.is_duplicate());
    assert_eq!(
        [
            e1.event().id,
            e2.event().id,
            e3.event().id,
            e4.event().id,
            e5.event().id
        ],
        [1, 2, 3, 4, 5]
    );
    assert_eq!(e2.event().created_at - e1.event().created_at, 50);
    assert!(e4.event().interrupted);
    Ok(())
}

async fn verify_isolation_and_queries(
    store: &Arc<dyn EventStore>,
    clock: &Arc<ManualClock>,
) -> TestResult {
    let bot_a = BotId::new("bot_alpha")?;
    let bot_b = BotId::new("bot_beta")?;
    let ch_1 = SourceId::new("cli:main")?;
    let ch_2 = SourceId::new("web:tab1")?;
    seed_timelines(store, clock, &bot_a, &ch_1).await?;

    // Three-timeline physical isolation.
    let fg_all = store.list_since(Timeline::Foreground, 0, 10).await?;
    assert_eq!(
        fg_all.iter().map(|ev| ev.id).collect::<Vec<_>>(),
        vec![1, 4, 5]
    );
    assert_eq!(
        store
            .list_since(Timeline::Bot(bot_a.as_str()), 0, 10)
            .await?
            .len(),
        1
    );
    assert!(
        store
            .list_since(Timeline::Bot(bot_b.as_str()), 0, 10)
            .await?
            .is_empty(),
        "expected empty bot_b timeline"
    );
    assert_eq!(
        store
            .list_since(Timeline::Channel(ch_1.as_str()), 0, 10)
            .await?
            .len(),
        1
    );
    assert!(
        store
            .list_since(Timeline::Channel(ch_2.as_str()), 0, 10)
            .await?
            .is_empty(),
        "expected empty ch_2 timeline"
    );

    // Cursor pagination (`list_since`), backward pagination (`list_before`), inclusive `range`,
    // and zero-limit / inverted / boundary cases.
    let after_1 = store.list_since(Timeline::Foreground, 1, 1).await?;
    assert_eq!(after_1.iter().map(|ev| ev.id).collect::<Vec<_>>(), vec![4]);
    verify_list_before_boundaries(store).await?;
    let fg_range = store.range(Timeline::Foreground, 1, 4, 10).await?;
    assert_eq!(
        fg_range.iter().map(|ev| ev.id).collect::<Vec<_>>(),
        vec![1, 4]
    );
    assert!(
        store
            .list_since(Timeline::Foreground, 0, 0)
            .await?
            .is_empty(),
        "expected empty list_since for limit 0"
    );
    assert!(
        store
            .range(Timeline::Foreground, 5, 1, 10)
            .await?
            .is_empty(),
        "expected empty inverted range"
    );
    assert!(
        store.range(Timeline::Foreground, 1, 5, 0).await?.is_empty(),
        "expected empty range for limit 0"
    );
    Ok(())
}

async fn verify_list_before_boundaries(store: &Arc<dyn EventStore>) -> TestResult {
    let fg_latest = store.list_before(Timeline::Foreground, None, 2).await?;
    assert_eq!(
        fg_latest.iter().map(|ev| ev.id).collect::<Vec<_>>(),
        vec![4, 5]
    );
    let fg_before_5 = store.list_before(Timeline::Foreground, Some(5), 2).await?;
    assert_eq!(
        fg_before_5.iter().map(|ev| ev.id).collect::<Vec<_>>(),
        vec![1, 4]
    );
    let fg_before_4 = store.list_before(Timeline::Foreground, Some(4), 2).await?;
    assert_eq!(
        fg_before_4.iter().map(|ev| ev.id).collect::<Vec<_>>(),
        vec![1]
    );
    assert!(
        store
            .list_before(Timeline::Foreground, Some(1), 2)
            .await?
            .is_empty(),
        "expected empty list_before(Some(1))"
    );
    assert!(
        store
            .list_before(Timeline::Foreground, Some(0), 2)
            .await?
            .is_empty(),
        "expected empty list_before(Some(0))"
    );
    assert_eq!(
        store
            .list_before(Timeline::Foreground, Some(u64::MAX), 2)
            .await?
            .iter()
            .map(|ev| ev.id)
            .collect::<Vec<_>>(),
        vec![4, 5]
    );
    assert!(
        store
            .list_before(Timeline::Foreground, None, 0)
            .await?
            .is_empty(),
        "expected empty list_before for limit 0"
    );
    Ok(())
}

async fn verify_idempotency_and_concurrency(store: &Arc<dyn EventStore>) -> TestResult {
    let ch_a = SourceId::new("cli:idem-a")?;
    let ch_b = SourceId::new("cli:idem-b")?;

    // Same idempotency key on the SAME stream deduplicates; on a DIFFERENT stream creates anew.
    let first = store
        .append(NewEvent::channel(
            ch_a.clone(),
            None,
            EventKind::User {
                parts: vec![Part::text("hello")],
            },
            Some("k-1".to_owned()),
        ))
        .await?;
    let dup = store
        .append(NewEvent::channel(
            ch_a.clone(),
            None,
            EventKind::User {
                parts: vec![Part::text("hello-retry")],
            },
            Some("k-1".to_owned()),
        ))
        .await?;
    let other_stream = store
        .append(NewEvent::channel(
            ch_b,
            None,
            EventKind::User {
                parts: vec![Part::text("hello-other")],
            },
            Some("k-1".to_owned()),
        ))
        .await?;

    assert!(matches!(first, AppendOutcome::Created(_)));
    assert!(matches!(dup, AppendOutcome::Duplicate(_)));
    assert_eq!(first.event().id, dup.event().id);
    assert_eq!(first.event().idempotency_key.as_deref(), Some("k-1"));
    assert_eq!(dup.event().idempotency_key.as_deref(), Some("k-1"));
    assert!(matches!(other_stream, AppendOutcome::Created(_)));
    assert_ne!(first.event().id, other_stream.event().id);

    // `contains_idempotency_key` verifies bot-timeline dedup without inserting a row.
    let bot_idem = BotId::new("bot_idem_check")?;
    assert!(
        !store
            .contains_idempotency_key(Timeline::Bot(bot_idem.as_str()), "run-42")
            .await?
    );
    let bot_ev = store
        .append(
            NewEvent::bot(bot_idem.clone(), None, user_text("wake"), false)
                .with_idempotency_key(Some("run-42".to_owned())),
        )
        .await?;
    assert!(matches!(bot_ev, AppendOutcome::Created(_)));
    assert!(
        store
            .contains_idempotency_key(Timeline::Bot(bot_idem.as_str()), "run-42")
            .await?
    );
    assert!(
        !store
            .contains_idempotency_key(Timeline::Bot(bot_idem.as_str()), "run-other")
            .await?
    );

    // Concurrent idempotency race: 16 tasks racing on one key yield exactly 1 Created + 15 Duplicate.
    let mut set = JoinSet::new();
    for idx in 0..16_u32 {
        let store = Arc::clone(store);
        let ch = ch_a.clone();
        set.spawn(async move {
            store
                .append(NewEvent::channel(
                    ch,
                    None,
                    EventKind::User {
                        parts: vec![Part::text(format!("race-{idx}"))],
                    },
                    Some("k-race".to_owned()),
                ))
                .await
        });
    }

    let mut created_count = 0_usize;
    let mut seen_id = None;
    while let Some(joined) = set.join_next().await {
        let outcome = joined??;
        if !outcome.is_duplicate() {
            created_count += 1;
        }
        match seen_id {
            None => seen_id = Some(outcome.event().id),
            Some(expected) => assert_eq!(outcome.event().id, expected),
        }
    }
    assert_eq!(created_count, 1);
    Ok(())
}

async fn verify_exposed_idempotency_keys(store: &Arc<dyn EventStore>) -> TestResult {
    let bot_id = BotId::new("bot_idem_expose")?;
    let bot_ev = store
        .append(
            NewEvent::bot(bot_id.clone(), None, user_text("wake"), false)
                .with_idempotency_key(Some("bot-key-1".to_owned())),
        )
        .await?;
    assert_eq!(bot_ev.event().idempotency_key.as_deref(), Some("bot-key-1"));
    let bot_listed = store
        .list_since(Timeline::Bot(bot_id.as_str()), 0, 10)
        .await?;
    assert_eq!(bot_listed.len(), 1);
    assert_eq!(bot_listed[0].idempotency_key.as_deref(), Some("bot-key-1"));

    // Foreground internal "{len}:{source_id}:{raw_key}" prefix unwraps cleanly across append & reads.
    let fg_src = Source::new(SourceId::new("ext:bridge")?, "im");
    let fg_scoped = format!("{}:{}:msg-77", fg_src.id.as_str().len(), fg_src.id);
    let fg_ev = store
        .append(
            NewEvent::foreground(Some(fg_src), user_text("recorded"), false)
                .with_idempotency_key(Some(fg_scoped)),
        )
        .await?;
    assert_eq!(fg_ev.event().idempotency_key.as_deref(), Some("msg-77"));
    let fg_listed = store
        .range(Timeline::Foreground, fg_ev.event().id, fg_ev.event().id, 1)
        .await?;
    assert_eq!(fg_listed.len(), 1);
    assert_eq!(fg_listed[0].idempotency_key.as_deref(), Some("msg-77"));
    Ok(())
}

async fn verify_search_and_list_channels(
    store: &Arc<dyn EventStore>,
    clock: &Arc<ManualClock>,
) -> TestResult {
    let ch_search = SourceId::new("web:search-room")?;
    let ch_newest = SourceId::new("ios:phone-latest")?;
    let (e_user, e_assist, e_res, e_newest) =
        seed_search_events(store, clock, &ch_search, &ch_newest).await?;

    // Case-insensitive query matches across text & tool args in ascending order.
    let alpha_hits = store
        .search(
            Timeline::Channel(ch_search.as_str()),
            &EventSearchFilter {
                query: Some("alphaservice".to_owned()),
                limit: 10,
                ..EventSearchFilter::default()
            },
        )
        .await?;
    assert_eq!(
        alpha_hits.iter().map(|e| e.id).collect::<Vec<_>>(),
        vec![e_user.id, e_res.id]
    );

    // Kind + query + before_id cursor pagination.
    let tool_hits = store
        .search(
            Timeline::Channel(ch_search.as_str()),
            &EventSearchFilter {
                query: Some("workspace__exec".to_owned()),
                kinds: vec!["assistant".to_owned()],
                limit: 10,
                ..EventSearchFilter::default()
            },
        )
        .await?;
    assert_eq!(
        tool_hits.iter().map(|e| e.id).collect::<Vec<_>>(),
        vec![e_assist.id]
    );

    let paged_1 = store
        .search(
            Timeline::Channel(ch_search.as_str()),
            &EventSearchFilter {
                since_ms: Some(e_user.created_at),
                until_ms: Some(e_assist.created_at),
                limit: 1,
                ..EventSearchFilter::default()
            },
        )
        .await?;
    assert_eq!(
        paged_1.iter().map(|e| e.id).collect::<Vec<_>>(),
        vec![e_assist.id]
    );
    let paged_2 = store
        .search(
            Timeline::Channel(ch_search.as_str()),
            &EventSearchFilter {
                since_ms: Some(e_user.created_at),
                until_ms: Some(e_assist.created_at),
                before_id: Some(e_assist.id),
                limit: 1,
                ..EventSearchFilter::default()
            },
        )
        .await?;
    assert_eq!(
        paged_2.iter().map(|e| e.id).collect::<Vec<_>>(),
        vec![e_user.id]
    );

    // `list_channels` returns newest channel first with exact counts and obeys limit.
    let channels = store.list_channels(2).await?;
    assert_eq!(channels.len(), 2);
    assert_eq!(channels[0].source_id, ch_newest);
    assert_eq!(channels[0].last_event_id, e_newest.id);
    assert_eq!(channels[0].last_event_at_ms, e_newest.created_at);
    assert_eq!(channels[0].event_count, 1);
    assert_eq!(channels[1].source_id, ch_search);
    assert_eq!(channels[1].last_event_id, e_res.id);
    assert_eq!(channels[1].event_count, 3);
    Ok(())
}

async fn seed_search_events(
    store: &Arc<dyn EventStore>,
    clock: &Arc<ManualClock>,
    ch_search: &SourceId,
    ch_newest: &SourceId,
) -> Result<
    (
        proto::event::Event,
        proto::event::Event,
        proto::event::Event,
        proto::event::Event,
    ),
    Box<dyn std::error::Error + Send + Sync>,
> {
    clock.advance_ms(1_000);
    let e_user = store
        .append(NewEvent::channel(
            ch_search.clone(),
            Some(Source::new(ch_search.clone(), "web")),
            user_text("Deploy AlphaService to staging"),
            None,
        ))
        .await?
        .into_event();

    clock.advance_ms(500);
    let e_assist = store
        .append(NewEvent::channel(
            ch_search.clone(),
            None,
            EventKind::Assistant(AssistantTurn {
                parts: vec![Part::text("Checking deployment status")],
                reasoning: Vec::new(),
                calls: vec![CapabilityCall {
                    call_id: "c-deploy".to_owned(),
                    name: "ext_workspace__exec".to_owned(),
                    args: json!({ "cmd": "deploy alpha" }),
                    args_parse_error: None,
                }],
            }),
            None,
        ))
        .await?
        .into_event();

    clock.advance_ms(500);
    let e_res = store
        .append(NewEvent::channel(
            ch_search.clone(),
            None,
            EventKind::CapabilityResult {
                call_id: "c-deploy".to_owned(),
                parts: vec![Part::text("AlphaService healthy")],
                is_error: false,
            },
            None,
        ))
        .await?
        .into_event();

    clock.advance_ms(500);
    let e_newest = store
        .append(NewEvent::channel(
            ch_newest.clone(),
            Some(Source::new(ch_newest.clone(), "ios")),
            user_text("ping from phone"),
            None,
        ))
        .await?
        .into_event();

    Ok((e_user, e_assist, e_res, e_newest))
}

async fn verify_reply_to_persistence(store: &Arc<dyn EventStore>) -> TestResult {
    let ch = SourceId::new("cli:reply-conformance")?;
    let parent = store
        .append(NewEvent::channel(
            ch.clone(),
            None,
            user_text("parent message"),
            Some("k-parent".to_owned()),
        ))
        .await?
        .into_event();
    assert_eq!(parent.reply_to, None);

    let replied = store
        .append(
            NewEvent::channel(
                ch.clone(),
                None,
                user_text("replying to parent"),
                Some("k-reply-1".to_owned()),
            )
            .with_reply_to(Some(parent.id)),
        )
        .await?;
    assert_eq!(replied.event().reply_to, Some(parent.id));

    let dup = store
        .append(
            NewEvent::channel(
                ch.clone(),
                None,
                user_text("replying retry"),
                Some("k-reply-1".to_owned()),
            )
            .with_reply_to(Some(parent.id)),
        )
        .await?;
    assert!(dup.is_duplicate());
    assert_eq!(dup.event().reply_to, Some(parent.id));

    let by_range = store
        .range(
            Timeline::Channel(ch.as_str()),
            replied.event().id,
            replied.event().id,
            1,
        )
        .await?;
    assert_eq!(by_range.len(), 1);
    assert_eq!(by_range[0].reply_to, Some(parent.id));

    let latest = store
        .list_before(Timeline::Channel(ch.as_str()), None, 2)
        .await?;
    assert_eq!(latest.len(), 2);
    assert_eq!(latest[0].reply_to, None);
    assert_eq!(latest[1].reply_to, Some(parent.id));
    Ok(())
}

async fn verify_foreground_commit_ledger(store: &Arc<dyn EventStore>) -> TestResult {
    let before = store.foreground_head().await?;
    assert!(before.version >= 1);

    // Passive `append` onto Foreground advances version (`turn_id = None`), while duplicate skips bump.
    let passive_src = Source::new(SourceId::new("ext:voice")?, "voice");
    let passive = store
        .append(
            NewEvent::foreground(Some(passive_src.clone()), user_text("voice recap"), false)
                .with_idempotency_key(Some("9:ext:voice:v-1".to_owned())),
        )
        .await?;
    assert!(!passive.is_duplicate());
    let after_passive = store.foreground_head().await?;
    assert_eq!(after_passive.version, before.version + 1);
    assert_eq!(after_passive.last_event_id, passive.event().id);

    let passive_dup = store
        .append(
            NewEvent::foreground(Some(passive_src), user_text("voice recap"), false)
                .with_idempotency_key(Some("9:ext:voice:v-1".to_owned())),
        )
        .await?;
    assert!(passive_dup.is_duplicate());
    assert_eq!(store.foreground_head().await?, after_passive);

    // Atomic batch `commit_foreground` succeeds on matching expected_version.
    let footprint = ForegroundCommitFootprint {
        reads: vec!["kernel:bot:*".to_owned()],
        writes: vec!["kernel:channel:cli:mac".to_owned()],
        summary: "replied to cli:mac".to_owned(),
    };
    let committed = store
        .commit_foreground(
            after_passive.version,
            Some(77),
            vec![
                NewEvent::foreground(None, user_text("batch u1"), false)
                    .with_idempotency_key(Some("kernel:channel_input:9001".to_owned())),
                NewEvent::foreground(
                    None,
                    EventKind::Assistant(AssistantTurn {
                        parts: vec![Part::text("batch a1")],
                        reasoning: Vec::new(),
                        calls: Vec::new(),
                    }),
                    false,
                ),
            ],
            footprint.clone(),
        )
        .await?;
    let ForegroundCommitOutcome::Committed { commit, events } = committed else {
        return Err("expected Committed outcome".into());
    };
    assert_eq!(commit.version, after_passive.version + 1);
    assert_eq!(commit.turn_id, Some(77));
    assert_eq!(events.len(), 2);
    assert_eq!(commit.first_event_id, events[0].id);
    assert_eq!(commit.last_event_id, events[1].id);
    assert_eq!(commit.footprint, footprint);

    verify_foreground_commit_guards(store, after_passive, &commit).await?;

    // Delta range query returns exactly (before.version, commit.version] in ascending order.
    let deltas = store.list_foreground_commits_since(before.version).await?;
    assert_eq!(deltas.len(), 2);
    assert_eq!(deltas[0].version, after_passive.version);
    assert_eq!(deltas[0].turn_id, None);
    assert!(deltas[0].footprint.summary.contains("voice recap"));
    assert_eq!(deltas[1], commit);

    // Upper-bounded range pinned to `after_passive.last_event_id` excludes later committed turns.
    let pinned_events = store
        .range(Timeline::Foreground, 1, after_passive.last_event_id, 64)
        .await?;
    assert!(
        pinned_events
            .iter()
            .all(|ev| ev.id <= after_passive.last_event_id),
        "upper-bounded snapshot read must exclude events committed after snapshot head"
    );
    assert_eq!(
        pinned_events.last().map(|ev| ev.id),
        Some(after_passive.last_event_id)
    );
    Ok(())
}

async fn verify_foreground_commit_guards(
    store: &Arc<dyn EventStore>,
    stale_head: ForegroundHead,
    commit: &kernel::store::ForegroundCommit,
) -> TestResult {
    // Stale expected_version returns VersionConflict without writing any events.
    let conflict = store
        .commit_foreground(
            stale_head.version,
            Some(78),
            vec![NewEvent::foreground(None, user_text("stale"), false)],
            ForegroundCommitFootprint::default(),
        )
        .await?;
    assert_eq!(
        conflict,
        ForegroundCommitOutcome::VersionConflict {
            current_version: commit.version
        }
    );
    assert_eq!(
        store.foreground_head().await?,
        ForegroundHead {
            version: commit.version,
            last_event_id: commit.last_event_id,
        }
    );

    // Invalid empty batch, non-Foreground stream, and duplicate idempotency key fail cleanly.
    assert!(
        store
            .commit_foreground(
                commit.version,
                Some(79),
                Vec::new(),
                ForegroundCommitFootprint::default()
            )
            .await
            .is_err()
    );
    assert!(
        store
            .commit_foreground(
                commit.version,
                Some(79),
                vec![NewEvent::channel(
                    SourceId::new("cli:wrong")?,
                    None,
                    user_text("wrong"),
                    None
                )],
                ForegroundCommitFootprint::default()
            )
            .await
            .is_err()
    );
    assert!(
        store
            .commit_foreground(
                commit.version,
                Some(79),
                vec![
                    NewEvent::foreground(None, user_text("dup"), false)
                        .with_idempotency_key(Some("kernel:channel_input:9001".to_owned()))
                ],
                ForegroundCommitFootprint::default()
            )
            .await
            .is_err()
    );
    Ok(())
}
