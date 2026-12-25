// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Exercise the mobile owner over signed loopback HTTP. The native sensor
//! cannot supply a fix until the test explicitly completes its callback.
use super::{
    faults::{Connected, Reply, with_responses, with_responses_timeout},
    host,
};
use crate::harness::TestResult;
use gateway::protocol::PATH_CONTROL;
use o_machine_roamie_core::{
    capture::{CaptureMode, FRAME_BYTES, SpeechSignal},
    contract::{
        identifiers::LocalMessageId,
        lifecycle::ApplicationState,
        voice::{
            SpeechAvailability, SpeechRecognitionState, VoiceCaptureState, VoiceInputFormat,
            VoiceInteractionMode,
        },
    },
    runtime::{
        LocationFix, LocationPermission as Permission, LocationPurpose as Purpose, LocationReading,
        LocationSensor, MobilePlatform, UtteranceOutcome, VoiceAction,
    },
    storage::StagedAttachment,
};
use proto::{Signal, signal::RuntimeChangeKind, wire::ControlRequest};
use serde_json::{Value, json};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::sync::{Notify, mpsc, oneshot};

type Observation = (Purpose, oneshot::Sender<Option<LocationReading>>);

struct Sensor {
    events: mpsc::UnboundedSender<Observation>,
    interactive: Arc<(AtomicBool, Notify)>,
}

impl LocationSensor for Sensor {
    async fn wait_interactive(&self) -> bool {
        loop {
            let notified = self.interactive.1.notified();
            if self.interactive.0.load(Ordering::Acquire) {
                return true;
            }
            notified.await;
        }
    }

    async fn observe(&self, purpose: Purpose) -> Option<LocationReading> {
        let (reply, result) = oneshot::channel();
        self.events.send((purpose, reply)).ok()?;
        result.await.ok()?
    }
}

fn start(app: &Connected) -> mpsc::UnboundedReceiver<Observation> {
    start_with_interactive(app, true).0
}

fn start_with_interactive(
    app: &Connected,
    initially_interactive: bool,
) -> (
    mpsc::UnboundedReceiver<Observation>,
    Arc<(AtomicBool, Notify)>,
) {
    let (events_tx, events_rx) = mpsc::unbounded_channel();
    let interactive = Arc::new((AtomicBool::new(initially_interactive), Notify::new()));
    let sensor = Sensor {
        events: events_tx,
        interactive: Arc::clone(&interactive),
    };
    let runtime = app.runtime.clone();
    tokio::spawn(async move { runtime.serve_location(MobilePlatform::Ios, sensor).await });
    (events_rx, interactive)
}

fn reading(permission: Permission, with_fix: bool) -> LocationReading {
    LocationReading {
        permission,
        fix: with_fix.then_some(LocationFix {
            latitude: 31.234_567,
            longitude: 121.491_234,
            accuracy_m: 17.5,
            observed_age_ms: 0,
        }),
    }
}

async fn answer(
    events: &mut mpsc::UnboundedReceiver<Observation>,
    expected: Purpose,
    permission: Permission,
    with_fix: bool,
) -> TestResult {
    let (purpose, tx) = events.recv().await.ok_or("lost sensor")?;
    assert_eq!(purpose, expected);
    tx.send(Some(reading(permission, with_fix)))
        .map_err(|_| "sensor cancelled")?;
    Ok(())
}

fn directory(package: &str, epoch: u64) -> Value {
    json!({"ok":true,"payload":{"extensions":[{
        "id":"phone","package":package,"connected":true,"epoch":epoch,
        "control_namespaces":["phone"],"interfaces":["location@1.0"],
        "permissions":{"extension_id":"phone"},
        "management":{"kind":"supervised","enabled":true,"state":"running"}
    }]}})
}

fn owner(app: &Connected) -> TestResult {
    app.next_reply(
        PATH_CONTROL,
        Reply::Control(directory("omachine/location", 1)),
    )
}

fn provider(app: &Connected) -> TestResult {
    owner(app)?;
    app.next_reply(
        PATH_CONTROL,
        Reply::Control(json!({"ok":true,"payload":{"services":[{
            "namespace":"phone","owner":"ext:phone","interface":"location@1.0",
            "actions":[{"name":"watch"},{"name":"resolve"}]
        }]}})),
    )
}

fn capture(app: &Connected, payload: &Value) -> TestResult<oneshot::Receiver<ControlRequest>> {
    let (tx, rx) = oneshot::channel();
    app.next_reply(
        PATH_CONTROL,
        Reply::CaptureControl(tx, json!({"ok":true,"payload":payload})),
    )?;
    Ok(rx)
}

#[tokio::test]
async fn no_sensor_access_for_a_lookalike_service() -> TestResult {
    with_responses(async |app| {
        let denied = app.hold_reply(
            PATH_CONTROL,
            Reply::Control(directory("unrelated/location", 1)),
        )?;
        let mut events = start(&app);
        denied.arrived.await?;
        let _ = denied.release.send(());
        assert!(
            tokio::time::timeout(Duration::from_millis(250), events.recv())
                .await
                .is_err()
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn coarse_watch_and_permission_downgrade_discard_subgrid_precision() -> TestResult {
    with_responses(async |app| {
        provider(&app)?;
        owner(&app)?;
        let watch = capture(&app, &json!({"request":"a".repeat(32)}))?;
        owner(&app)?;
        owner(&app)?;
        let resolution = capture(&app, &json!({}))?;
        let mut events = start(&app);
        answer(&mut events, Purpose::Coarse, Permission::Precise, true).await?;
        answer(&mut events, Purpose::Permission, Permission::Precise, false).await?;
        let request = watch.await?;
        assert_eq!(request.op, "phone.watch");
        assert_eq!(request.payload["coarse"]["latitude_e2"], 3123);
        assert!(request.payload["coarse"].get("latitude").is_none());
        assert!(request.payload["coarse"]["observed_age_ms"].is_u64());
        // Default 30s response_timeout caps wait_ms safely to 20s.
        assert_eq!(request.payload["wait_ms"], 20_000);
        assert_ne!(
            request.payload["installation"],
            app.session.pairing_instance_id().await?
        );
        answer(&mut events, Purpose::Current, Permission::Precise, true).await?;
        answer(
            &mut events,
            Purpose::Permission,
            Permission::Approximate,
            false,
        )
        .await?;
        let reply = resolution.await?;
        assert_eq!(reply.op, "phone.resolve");
        assert_eq!(
            reply.payload["installation"],
            request.payload["installation"]
        );
        assert_eq!(reply.payload["request"], "a".repeat(32));
        assert_eq!(reply.payload["outcome"]["kind"], "approximate");
        assert_eq!(reply.payload["outcome"]["fix"]["latitude_e2"], 3123);
        assert!(reply.payload["outcome"]["fix"]["observed_age_ms"].is_u64());
        assert!(reply.payload["outcome"]["fix"].get("latitude").is_none());
        Ok(())
    })
    .await
}

#[tokio::test]
async fn background_drops_the_in_flight_native_request() -> TestResult {
    with_responses(async |app| {
        provider(&app)?;
        let watch = capture(&app, &json!({"request":"b".repeat(32)}))?;
        owner(&app)?;
        let mut events = start(&app);
        answer(
            &mut events,
            Purpose::Coarse,
            Permission::Undetermined,
            false,
        )
        .await?;
        assert!(watch.await?.payload.get("coarse").is_none());
        let (purpose, mut pending) = events.recv().await.ok_or("missing location request")?;
        assert_eq!(purpose, Purpose::Current);
        let mut state = host();
        state.application = ApplicationState::Background;
        app.runtime.update_host(state).await?;
        pending.closed().await;
        assert!(
            pending
                .send(Some(reading(Permission::Precise, true)))
                .is_err()
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn switching_pairings_drops_the_native_result_even_on_the_same_machine() -> TestResult {
    with_responses(async |app| {
        let second = super::enroll(
            &app.runtime,
            &app.admin,
            sdk::CreatePairingRequest::full(None),
        )
        .await?;
        provider(&app)?;
        let watch = capture(&app, &json!({"request":"c".repeat(32)}))?;
        owner(&app)?;
        let mut events = start(&app);
        answer(
            &mut events,
            Purpose::Coarse,
            Permission::Undetermined,
            false,
        )
        .await?;
        let _ = watch.await?;
        let (purpose, mut pending) = events.recv().await.ok_or("missing location request")?;
        assert_eq!(purpose, Purpose::Current);
        let next = app.runtime.activate(&second).await?;
        assert_ne!(next.id(), app.session.id());
        pending.closed().await;
        assert!(
            pending
                .send(Some(reading(Permission::Precise, true)))
                .is_err()
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn replaced_provider_cannot_trigger_a_permission_prompt() -> TestResult {
    with_responses(async |app| {
        provider(&app)?;
        let watch = capture(&app, &json!({"request":"d".repeat(32)}))?;
        let recheck = app.hold_reply(
            PATH_CONTROL,
            Reply::Control(directory("omachine/location", 2)),
        )?;
        let mut events = start(&app);
        answer(
            &mut events,
            Purpose::Coarse,
            Permission::Undetermined,
            false,
        )
        .await?;
        let _ = watch.await?;
        recheck.arrived.await?;
        let _ = recheck.release.send(());
        assert!(
            tokio::time::timeout(Duration::from_millis(250), events.recv())
                .await
                .is_err()
        );
        Ok(())
    })
    .await
}

pub(super) async fn hold_watch(app: &Connected) -> TestResult<oneshot::Sender<()>> {
    provider(app)?;
    let watch = app.hold_reply(PATH_CONTROL, Reply::Forward)?;
    let mut events = start(app);
    answer(
        &mut events,
        Purpose::Coarse,
        Permission::Undetermined,
        false,
    )
    .await?;
    watch.arrived.await?;
    Ok(watch.release)
}

#[tokio::test]
async fn interrupted_watch_rediscovers_without_leaving_the_foreground() -> TestResult {
    with_responses(async |app| {
        provider(&app)?;
        app.next_reply(PATH_CONTROL, Reply::Control(json!({"ok":false})))?;
        provider(&app)?;
        let next = capture(&app, &json!({"request":null}))?;
        let mut events = start(&app);
        answer(
            &mut events,
            Purpose::Coarse,
            Permission::Undetermined,
            false,
        )
        .await?;
        answer(
            &mut events,
            Purpose::Coarse,
            Permission::Undetermined,
            false,
        )
        .await?;
        assert_eq!(next.await?.op, "phone.watch");
        Ok(())
    })
    .await
}

#[tokio::test]
async fn failed_watch_does_not_poison_coarse_refresh_state() -> TestResult {
    with_responses(async |app| {
        // First attempt obtains a coarse fix, but WATCH fails with !ok.
        provider(&app)?;
        owner(&app)?;
        app.next_reply(PATH_CONTROL, Reply::Control(json!({"ok":false})))?;
        // Rediscovery must STILL sample Coarse (not Permission) and send coarse.
        provider(&app)?;
        owner(&app)?;
        let retry_watch = capture(&app, &json!({"request":null}))?;
        let mut events = start(&app);
        answer(&mut events, Purpose::Coarse, Permission::Precise, true).await?;
        answer(&mut events, Purpose::Permission, Permission::Precise, false).await?;
        answer(&mut events, Purpose::Coarse, Permission::Precise, true).await?;
        answer(&mut events, Purpose::Permission, Permission::Precise, false).await?;
        let req = retry_watch.await?;
        assert_eq!(req.op, "phone.watch");
        assert!(req.payload.get("coarse").is_some());
        Ok(())
    })
    .await
}

#[tokio::test]
async fn provider_is_cached_across_watch_rollover_without_rediscovery() -> TestResult {
    with_responses(async |app| {
        // Only ONE initial provider discovery (ext.list + control.list),
        // followed directly by two consecutive phone.watch calls (zero extra discovery RPCs).
        provider(&app)?;
        owner(&app)?;
        let first = capture(&app, &json!({"request":null}))?;
        let second = capture(&app, &json!({"request":null}))?;
        let mut events = start(&app);
        answer(&mut events, Purpose::Coarse, Permission::Precise, true).await?;
        answer(&mut events, Purpose::Permission, Permission::Precise, false).await?;
        assert_eq!(first.await?.op, "phone.watch");
        // Second rollover uses Permission (within 2 min) and reuses cached provider.
        answer(&mut events, Purpose::Permission, Permission::Precise, false).await?;
        let req = second.await?;
        assert_eq!(req.op, "phone.watch");
        assert!(req.payload.get("coarse").is_none());
        Ok(())
    })
    .await
}

#[tokio::test]
async fn runtime_changed_signal_wakes_uninstalled_discovery_immediately() -> TestResult {
    with_responses(async |app| {
        // Initial discovery sees no location extension -> enters Refused (60s wait).
        let refused = app.hold_reply(
            PATH_CONTROL,
            Reply::Control(directory("unrelated/location", 1)),
        )?;
        // Queue the real provider for the post-signal rediscovery.
        provider(&app)?;
        let watch = capture(&app, &json!({"request":null}))?;
        let mut events = start(&app);
        refused.arrived.await?;
        // Emit RuntimeChanged while discovery is still in flight so the test also proves
        // signals arriving during poll() are never lost into the 60s UNINSTALLED_BACKOFF.
        app.signals().publish(Signal::RuntimeChanged {
            kind: RuntimeChangeKind::ControlNamespaces,
        });
        let _ = refused.release.send(());
        // Wakes well below the 60s Refused interval and begins watching immediately.
        tokio::time::timeout(
            Duration::from_secs(6),
            answer(
                &mut events,
                Purpose::Coarse,
                Permission::Undetermined,
                false,
            ),
        )
        .await??;
        assert_eq!(watch.await?.op, "phone.watch");
        Ok(())
    })
    .await
}

enum SendTrigger {
    Transcript,
    Composition,
    Recording,
}

async fn submit_send_trigger(app: &Connected, trigger: SendTrigger) -> TestResult {
    match trigger {
        SendTrigger::Transcript => {
            let mut voice_host = host();
            voice_host.device.voice.microphone_permitted = true;
            voice_host.device.voice.recognition = SpeechAvailability::OnlineOnly;
            app.runtime.update_host(voice_host).await?;
            app.session
                .voice(VoiceAction::Start {
                    mode: VoiceInteractionMode::PushToTalk,
                    format: VoiceInputFormat::Dictation,
                })
                .await?;
            let VoiceCaptureState::Listening { operation_id, .. } =
                app.session.voice_snapshot().await?.capture
            else {
                return Err("expected listening capture".into());
            };
            app.session.voice(VoiceAction::Finish(operation_id)).await?;
            app.session
                .submit_transcript(operation_id, LocalMessageId::new(1)?, "Near me?".into())
                .await?;
        }
        SendTrigger::Composition => {
            let instance = app.session.pairing_instance_id().await?;
            let draft = app.runtime.open_composition(instance.clone(), None).await?;
            let saved = app
                .runtime
                .save_composition(instance, None, draft.revision, "Draft".into(), None)
                .await?;
            app.session
                .enqueue_composition(saved, Vec::new(), Vec::new())
                .await?;
        }
        SendTrigger::Recording => {
            let mut voice_host = host();
            voice_host.device.voice.microphone_permitted = true;
            voice_host.device.voice.recognition = SpeechAvailability::OnlineOnly;
            app.runtime.update_host(voice_host).await?;
            app.session
                .voice(VoiceAction::Start {
                    mode: VoiceInteractionMode::PushToTalk,
                    format: VoiceInputFormat::AudioMessage,
                })
                .await?;
            let VoiceCaptureState::Listening {
                operation_id: rec_op,
                ..
            } = app.session.voice_snapshot().await?.capture
            else {
                return Err("expected recording capture".into());
            };
            app.session.voice(VoiceAction::Finish(rec_op)).await?;
            app.session
                .submit_recording(
                    rec_op,
                    StagedAttachment {
                        local_message_id: LocalMessageId::new(2)?,
                        attachment_id:
                            o_machine_roamie_core::contract::identifiers::LocalAttachmentId::new(
                                2,
                            )?,
                        mime: "audio/wav".into(),
                        name: Some("voice.wav".into()),
                        content: vec![1, 2, 3, 4],
                    },
                )
                .await?;
        }
    }
    Ok(())
}

#[tokio::test]
async fn cold_sensor_and_voice_or_composition_send_wake_idle_watch_immediately() -> TestResult {
    for trigger in [
        SendTrigger::Transcript,
        SendTrigger::Composition,
        SendTrigger::Recording,
    ] {
        with_responses(async |app| {
            provider(&app)?;
            // Hold the initial idle WATCH open after a cold sensor returns fix=None.
            let held_watch =
                app.hold_reply(PATH_CONTROL, Reply::Control(json!({"request":null})))?;
            // Prepare replies for the send-triggered immediate coarse refresh.
            owner(&app)?;
            let replacement = capture(&app, &json!({"request":null}))?;
            let mut events = start(&app);
            // Cold sensor: Precise permission but fix=None -> must NOT poison refreshed.
            answer(&mut events, Purpose::Coarse, Permission::Precise, false).await?;
            held_watch.arrived.await?;

            submit_send_trigger(&app, trigger).await?;

            // Idle WATCH is woken immediately to sample Coarse and push a replacement WATCH.
            tokio::time::timeout(
                Duration::from_secs(6),
                answer(&mut events, Purpose::Coarse, Permission::Precise, true),
            )
            .await??;
            answer(&mut events, Purpose::Permission, Permission::Precise, false).await?;
            let req = replacement.await?;
            assert_eq!(req.op, "phone.watch");
            assert_eq!(req.payload["coarse"]["latitude_e2"], 3123);
            let _ = held_watch.release.send(());
            Ok(())
        })
        .await?;
    }
    Ok(())
}

#[tokio::test]
async fn inactive_and_unfocused_host_parks_without_discovery_storm() -> TestResult {
    with_responses(async |app| {
        // Start unfocused (simulating Android split-screen WindowAccess.VISIBLE):
        // zero discovery HTTP calls must be made until interactive focus returns.
        let discovery = app.hold_reply(
            PATH_CONTROL,
            Reply::Control(directory("omachine/location", 1)),
        )?;
        app.next_reply(
            PATH_CONTROL,
            Reply::Control(json!({"ok":true,"payload":{"services":[{
                "namespace":"phone","owner":"ext:phone","interface":"location@1.0",
                "actions":[{"name":"watch"},{"name":"resolve"}]
            }]}})),
        )?;
        let watch = app.hold_reply(PATH_CONTROL, Reply::Control(json!({"request":null})))?;
        let (mut events, interactive) = start_with_interactive(&app, false);
        assert!(
            tokio::time::timeout(Duration::from_millis(200), events.recv())
                .await
                .is_err()
        );
        // Release focus -> discovery proceeds immediately.
        interactive.0.store(true, Ordering::Release);
        interactive.1.notify_waiters();
        discovery.arrived.await?;
        let _ = discovery.release.send(());
        answer(
            &mut events,
            Purpose::Coarse,
            Permission::Undetermined,
            false,
        )
        .await?;
        watch.arrived.await?;

        // Transition to Inactive while the watch is held -> watch parks cleanly
        // without rolling over into another sensor read.
        let mut inactive = host();
        inactive.application = ApplicationState::Inactive;
        app.runtime.update_host(inactive).await?;
        let _ = watch.release.send(());
        assert!(
            tokio::time::timeout(Duration::from_millis(200), events.recv())
                .await
                .is_err()
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn sensor_timeout_during_inactive_prompt_delivers_unavailable_resolve() -> TestResult {
    with_responses_timeout(Duration::from_secs(25), async |app| {
        provider(&app)?;
        let watch = capture(&app, &json!({"request":"f".repeat(32)}))?;
        owner(&app)?;
        owner(&app)?;
        let resolution = capture(&app, &json!({}))?;
        let mut events = start(&app);
        answer(
            &mut events,
            Purpose::Coarse,
            Permission::Undetermined,
            false,
        )
        .await?;
        let _ = watch.await?;
        // Current request starts and system permission sheet resigns active -> Inactive.
        let (purpose, _pending) = events.recv().await.ok_or("missing current request")?;
        assert_eq!(purpose, Purpose::Current);
        let mut inactive = host();
        inactive.application = ApplicationState::Inactive;
        app.runtime.update_host(inactive).await?;
        // Advance only past SENSOR_TIMEOUT (16s) while still Inactive, then resume
        // real time for the loopback HTTP RESOLVE delivery.
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(16) + Duration::from_millis(100)).await;
        tokio::time::resume();
        // Phone must deliver RESOLVE(Unavailable) directly without calling observe(Permission).
        let reply = resolution.await?;
        assert_eq!(reply.op, "phone.resolve");
        assert_eq!(reply.payload["request"], "f".repeat(32));
        assert_eq!(reply.payload["outcome"]["kind"], "unavailable");
        // Verify no observe(Permission) call was attempted while Inactive.
        assert!(events.try_recv().is_err());
        Ok(())
    })
    .await
}

#[tokio::test]
async fn hands_free_dictation_enqueued_wakes_idle_location_watch() -> TestResult {
    const SAMPLE: &[u8] = include_bytes!("../../fixtures/nihao.wav");
    const SILENCE: [u8; FRAME_BYTES] = [0; FRAME_BYTES];

    with_responses(async |app| {
        provider(&app)?;
        let held_watch = app.hold_reply(PATH_CONTROL, Reply::Control(json!({"request":null})))?;
        let mut events = start(&app);
        answer(&mut events, Purpose::Coarse, Permission::Precise, false).await?;
        held_watch.arrived.await?;

        // Queue Speech control responses before waking the idle location watch.
        app.next_reply(
            PATH_CONTROL,
            Reply::Control(json!({"ok":true,"payload":{"services":[{
                "namespace":"speech","owner":"ext:speech","interface":"speech@1.1",
                "actions":[{"name":"status"},{"name":"recognize"},{"name":"synthesize"},{"name":"preview"}]
            }]}})),
        )?;
        app.next_reply(
            PATH_CONTROL,
            Reply::Control(json!({"ok":true,"payload":{"text":"What is near me?"}})),
        )?;
        owner(&app)?;
        let replacement = capture(&app, &json!({"request":null}))?;

        let mut voice_host = host();
        voice_host.device.voice.microphone_permitted = true;
        voice_host.device.voice.recognition = SpeechAvailability::OnlineOnly;
        voice_host.device.voice.playback = SpeechAvailability::OnlineOnly;
        app.runtime.update_host(voice_host).await?;
        app.session
            .voice(VoiceAction::Start {
                mode: VoiceInteractionMode::HandsFree,
                format: VoiceInputFormat::Dictation,
            })
            .await?;
        let VoiceCaptureState::Listening {
            operation_id: capture_op,
            ..
        } = app.session.voice_snapshot().await?.capture
        else {
            return Err("expected hands-free listening capture".into());
        };
        let microphone = app
            .session
            .open_capture(capture_op, CaptureMode::HandsFree)
            .await?;
        let speech_frames = &SAMPLE[om_ext_speech::wave::HEADER_BYTES..][..15 * FRAME_BYTES];
        for frame in speech_frames.as_chunks::<FRAME_BYTES>().0 {
            if microphone.accept_frame(frame, true)?.signal == SpeechSignal::Start {
                app.session
                    .voice(VoiceAction::SpeechDetected(capture_op))
                    .await?;
            }
        }
        let mut ended = false;
        for _ in 0..100 {
            if microphone.accept_frame(&SILENCE, true)?.signal == SpeechSignal::End {
                app.session
                    .voice(VoiceAction::SpeechEnded(capture_op))
                    .await?;
                ended = true;
                break;
            }
        }
        assert!(ended);
        let SpeechRecognitionState::Finalizing {
            operation_id: finalize_op,
        } = app.session.voice_snapshot().await?.recognition
        else {
            return Err("expected finalizing recognition".into());
        };
        assert_eq!(
            app.session
                .transcribe_utterance("speech".into(), finalize_op, LocalMessageId::new(1)?)
                .await?,
            UtteranceOutcome::Enqueued
        );

        tokio::time::timeout(
            Duration::from_secs(6),
            answer(&mut events, Purpose::Coarse, Permission::Precise, true),
        )
        .await??;
        answer(&mut events, Purpose::Permission, Permission::Precise, false).await?;
        let req = replacement.await?;
        assert_eq!(req.op, "phone.watch");
        assert_eq!(req.payload["coarse"]["latitude_e2"], 3123);
        let _ = held_watch.release.send(());
        Ok(())
    })
    .await
}
