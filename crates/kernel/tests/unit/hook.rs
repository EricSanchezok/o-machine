// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `HookRegistry` validation/ordering and `ObserveBus` unit tests.

use std::sync::Arc;

use async_trait::async_trait;
use kernel::hook::{
    BeforeInferOutput, Hook, HookContext, HookFailurePolicy, HookMeta, HookPoint, HookRegistry,
};
use kernel::observe::{ObserveBus, ObserveRecv};
use proto::Actor;
use proto::hook::{HookInput, HookOutput};
use proto::observe::{ObserveEvent, ObserveFilter, ObserveTopic};

struct NoopHook;

#[async_trait]
impl Hook for NoopHook {
    async fn call(&self, _input: HookInput, _ctx: HookContext) -> kernel::Result<HookOutput> {
        Ok(HookOutput::BeforeInfer(BeforeInferOutput::default()))
    }
}

#[test]
fn hook_registry_enforces_validation_deterministic_ordering_and_unregister()
-> Result<(), Box<dyn std::error::Error>> {
    let reg = HookRegistry::new();
    let noop: Arc<dyn Hook> = Arc::new(NoopHook);

    // Invalid hook_id, zero timeout, BeforeInfer+FailClosed, and non-BeforeCapability heartbeat are rejected.
    assert!(
        reg.register(
            "ext",
            HookMeta::new("Bad ID!", HookPoint::BeforeInfer),
            Arc::clone(&noop)
        )
        .is_err()
    );
    assert!(
        reg.register(
            "ext",
            HookMeta::new("zero", HookPoint::BeforeInfer).with_timeout_ms(0),
            Arc::clone(&noop)
        )
        .is_err()
    );
    assert!(
        reg.register(
            "ext",
            HookMeta::new("bad-policy", HookPoint::BeforeInfer)
                .with_on_error(HookFailurePolicy::FailClosed),
            Arc::clone(&noop)
        )
        .is_err()
    );
    assert!(
        reg.register(
            "ext",
            HookMeta::new("bad-hb", HookPoint::AfterCapability).with_heartbeat(true),
            Arc::clone(&noop)
        )
        .is_err()
    );

    // Valid registrations sort deterministically by (priority, owner, hook_id).
    reg.register(
        "zeta",
        HookMeta::new("h1", HookPoint::BeforeCapability)
            .with_priority(10)
            .with_on_error(HookFailurePolicy::FailClosed)
            .with_heartbeat(true),
        Arc::clone(&noop),
    )?;
    reg.register(
        "alpha",
        HookMeta::new("h2", HookPoint::BeforeCapability).with_priority(10),
        Arc::clone(&noop),
    )?;
    reg.register(
        "beta",
        HookMeta::new("h0", HookPoint::BeforeCapability).with_priority(-5),
        Arc::clone(&noop),
    )?;

    // Duplicate (owner, hook_id) is rejected.
    assert!(
        reg.register(
            "alpha",
            HookMeta::new("h2", HookPoint::BeforeCapability),
            Arc::clone(&noop)
        )
        .is_err()
    );

    let ordered: Vec<(String, String)> = reg
        .list()
        .into_iter()
        .map(|s| (s.owner, s.meta.hook_id))
        .collect();
    assert_eq!(
        ordered,
        vec![
            ("beta".to_owned(), "h0".to_owned()),
            ("alpha".to_owned(), "h2".to_owned()),
            ("zeta".to_owned(), "h1".to_owned()),
        ]
    );

    assert!(reg.unregister("alpha", "h2"));
    assert!(!reg.unregister("alpha", "h2"));
    assert!(
        !reg.list()
            .iter()
            .any(|s| s.owner == "alpha" && s.meta.hook_id == "h2")
    );
    Ok(())
}

#[test]
fn hook_registry_forbids_local_ext_prefix() {
    let reg = HookRegistry::new();
    let noop: Arc<dyn Hook> = Arc::new(NoopHook);

    assert!(
        reg.register(
            "ext:spoof",
            HookMeta::new("h1", HookPoint::BeforeInfer),
            noop,
        )
        .is_err()
    );
}

#[test]
fn observe_bus_filters_topics_reports_lag_and_never_blocks() {
    let bus = ObserveBus::new(16, 16);
    let mut sub = bus.subscribe(ObserveFilter::topics([ObserveTopic::Turns]));

    // Non-matching topic is skipped transparently.
    bus.publish(ObserveEvent::UsageRecorded {
        actor: "foreground".to_owned(),
        model: "m".to_owned(),
        vendor: "v".to_owned(),
        input_tokens: 1,
        cached_read_tokens: 0,
        cached_write_tokens: 0,
        output_tokens: 1,
        reasoning_tokens: 0,
        cost_usd: None,
        latency_ms: 10,
    });
    assert!(sub.try_recv().is_none());

    // Matching topic arrives cleanly.
    bus.publish(ObserveEvent::TurnFinished {
        actor: Actor::Foreground,
        turn_id: 7,
        aborted: false,
        final_event_id: Some(42),
    });
    assert!(matches!(
        sub.try_recv(),
        Some(ObserveRecv::Event(ObserveEvent::TurnFinished {
            turn_id: 7,
            ..
        }))
    ));

    // Overflowing the bounded ring never blocks publisher and surfaces Lagged to slow subscriber.
    for i in 0..32_u64 {
        bus.publish(ObserveEvent::TurnFinished {
            actor: Actor::Foreground,
            turn_id: i,
            aborted: false,
            final_event_id: None,
        });
    }
    assert!(matches!(
        sub.try_recv(),
        Some(ObserveRecv::Lagged {
            channel: proto::observe::ObserveChannel::Fact,
            ..
        })
    ));
}

#[test]
fn observe_bus_dual_channel_isolates_facts_from_stream_bursts() {
    use proto::observe::ObserveChannel;
    use proto::wire::StreamFrame;

    let bus = ObserveBus::new(32, 16);
    let mut fact_sub = bus.subscribe(ObserveFilter::topics([ObserveTopic::Turns]));
    let mut stream_sub = bus.subscribe(ObserveFilter::topics([ObserveTopic::Stream]));

    // Publish 3 facts, then flood stream channel with 2_000 deltas without draining fact_sub.
    for turn_id in 1..=3_u64 {
        bus.publish_fact_with(|| ObserveEvent::TurnFinished {
            actor: Actor::Foreground,
            turn_id,
            aborted: false,
            final_event_id: Some(turn_id),
        });
    }
    for i in 0..2_000_u64 {
        bus.publish_stream_with(|| ObserveEvent::Stream {
            actor: Actor::Foreground,
            turn_id: 1,
            frame: StreamFrame::Text {
                text: format!("tok-{i}"),
            },
        });
    }

    // Fact-only subscriber receives 100% of facts with ZERO lag.
    for expected in 1..=3_u64 {
        assert!(matches!(
            fact_sub.try_recv(),
            Some(ObserveRecv::Event(ObserveEvent::TurnFinished {
                turn_id,
                ..
            })) if turn_id == expected
        ));
    }
    assert!(fact_sub.try_recv().is_none());

    // Stream subscriber sees Stream-channel lag explicitly.
    assert!(matches!(
        stream_sub.try_recv(),
        Some(ObserveRecv::Lagged {
            channel: ObserveChannel::Stream,
            skipped,
        }) if skipped > 0
    ));

    // Once stream subscriber drops, publish_stream_with never evaluates its closure.
    drop(stream_sub);
    let mut evaluated = false;
    bus.publish_stream_with(|| {
        evaluated = true;
        ObserveEvent::Stream {
            actor: Actor::Foreground,
            turn_id: 99,
            frame: StreamFrame::End { event_id: None },
        }
    });
    assert!(
        !evaluated,
        "stream closure must not run without stream subscribers"
    );
}
