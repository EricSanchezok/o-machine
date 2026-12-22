// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A scripted Oracle exercises the actual Foreground send and its staged and released receipts.

use std::sync::Arc;

use super::harness::{TestResult, online, run_gateway};
use async_trait::async_trait;
use kernel::{
    CancelToken,
    oracle::{FinishReason, InferDelta, InferOutcome, InferRequest, ModelSpec, Oracle},
    store::BlobStore,
    telemetry::Usage,
};
use o_machine_roamie_core::{
    ChatSession,
    contract::{
        identifiers::LocalMessageId,
        voice::{
            SpeechAvailability, VoiceCapabilities, VoiceEffect, VoiceInputFormat,
            VoiceInteractionMode,
        },
    },
};
use proto::{
    StreamFrame,
    capability::{CapabilityCall, KERNEL_CAPABILITY_SEND},
    event::{AssistantTurn, EventKind, Part},
    wire::DataServerFrame,
};

pub(super) struct OrdinaryReply;

#[async_trait]
impl Oracle for OrdinaryReply {
    fn model(&self, name: &str) -> Option<ModelSpec> {
        Some(ModelSpec {
            id: name.into(),
            vendor: "test".into(),
            supported_mimes: vec!["text/*".into()],
            max_context_tokens: 128_000,
            max_output_tokens: 8_192,
            supports_reasoning: None,
        })
    }
    fn models(&self) -> Vec<ModelSpec> {
        self.model("foreground").into_iter().collect()
    }
    async fn infer(
        &self,
        request: InferRequest<'_>,
        _: &dyn BlobStore,
        _: &CancelToken,
        emit: &(dyn for<'d> Fn(InferDelta<'d>) + Send + Sync),
    ) -> kernel::Result<InferOutcome> {
        // Exercise a burst larger than the runtime inbox before the send receipt.
        for _ in 0..32 {
            emit(InferDelta::Reasoning("internal reasoning"));
            emit(InferDelta::Text("uncommitted text"));
        }
        let mut turn = AssistantTurn::default();
        let sent = request.context.items.iter().any(
            |item| matches!(item, EventKind::CapabilityResult { call_id, .. } if call_id == "emit"),
        );
        let finish_reason = if sent || request.capabilities.is_empty() {
            turn.parts.push(Part::text("internal completion"));
            FinishReason::Stop
        } else {
            turn.calls.push(CapabilityCall::new(
                "emit",
                KERNEL_CAPABILITY_SEND,
                serde_json::json!({"target": "mobile:loopback", "text": "ordinary answer"}),
            ));
            FinishReason::ToolCalls
        };
        Ok(InferOutcome {
            turn,
            finish_reason,
            usage: test_usage(request.model),
        })
    }
}

#[tokio::test]
async fn ordinary_unquoted_answer_plays_once_from_its_confirmed_channel_event() -> TestResult {
    run_gateway(Some(Arc::new(OrdinaryReply)), |client, id| async move {
        let mut environment = online();
        environment.device.voice = VoiceCapabilities {
            microphone_permitted: true,
            recognition: SpeechAvailability::OnDevice,
            playback: SpeechAvailability::OnDevice,
            ..VoiceCapabilities::default()
        };
        let mut chat = ChatSession::new(id.clone(), environment);
        let mut connection = client.connect_data("mobile").await?;
        let VoiceEffect::StartCapture { operation_id, .. } = chat.start_voice_capture(
            VoiceInteractionMode::HandsFree,
            VoiceInputFormat::Dictation,
            &id,
        )?
        else {
            return Err("capture did not start".into());
        };
        let local_id = LocalMessageId::new(7)?;
        chat.on_speech_detected(operation_id, &id)?;
        chat.on_speech_ended(operation_id, &id)?;
        chat.submit_transcript(operation_id, local_id, "question".into(), &id)?;
        let prepared = chat.prepare_delivery(local_id, &id)?;
        connection.send_frame(&prepared.frame).await?;
        let mut reply = None;
        let mut playback = Vec::new();
        let mut released = false;
        loop {
            let frame = connection.recv().await.ok_or("missing completion")??;
            let mut finished = false;
            match &frame {
                DataServerFrame::Event { event }
                    if matches!(event.kind, EventKind::Assistant(_)) =>
                {
                    assert_eq!(event.reply_to, None);
                    reply = Some(event.id);
                }
                DataServerFrame::Stream {
                    frame:
                        StreamFrame::CapabilityResult {
                            name,
                            staged: false,
                            is_error: false,
                            ..
                        },
                    ..
                } if name == KERNEL_CAPABILITY_SEND => released = true,
                DataServerFrame::Stream {
                    frame: StreamFrame::End { .. },
                    ..
                } => finished = true,
                _ => {}
            }
            if let Some(VoiceEffect::PlayReply { event_id, .. }) =
                chat.apply_data_frame(frame, &id)?
            {
                assert!(released);
                playback.push(event_id.get());
            }
            if finished {
                break;
            }
        }
        assert_eq!(playback, [reply.ok_or("missing channel reply")?]);
        assert_eq!(chat.snapshot().chat.messages.len(), 2);
        connection.close().await;
        Ok(())
    })
    .await
}

pub(super) fn test_usage(model: &str) -> Usage {
    Usage {
        model: model.into(),
        vendor: "test".into(),
        input_tokens: 80,
        output_tokens: 20,
        cached_read_tokens: 0,
        cached_write_tokens: 0,
        reasoning_tokens: 0,
        cost_usd: None,
        ttft_ms: Some(2),
        latency_ms: 8,
    }
}

struct WaitingForCancellation;

#[async_trait]
impl Oracle for WaitingForCancellation {
    fn model(&self, name: &str) -> Option<ModelSpec> {
        OrdinaryReply.model(name)
    }
    fn models(&self) -> Vec<ModelSpec> {
        OrdinaryReply.models()
    }

    async fn infer(
        &self,
        request: InferRequest<'_>,
        _: &dyn BlobStore,
        cancel: &CancelToken,
        _: &(dyn for<'d> Fn(InferDelta<'d>) + Send + Sync),
    ) -> kernel::Result<InferOutcome> {
        cancel.cancelled().await;
        Ok(InferOutcome {
            turn: AssistantTurn::default(),
            usage: test_usage(request.model),
            finish_reason: FinishReason::Cancelled,
        })
    }
}

#[tokio::test]
async fn runtime_only_cancels_a_bound_turn_and_waits_for_remote_completion() -> TestResult {
    use crate::{
        local_storage::{input, layout},
        runtime::{enroll, host, open, operator, wait_until},
    };
    use o_machine_roamie_core::{RoamieError, contract::identifiers::TurnId};
    run_gateway(
        Some(Arc::new(WaitingForCancellation)),
        |client, id| async move {
            let root = tempfile::tempdir()?;
            let runtime = open(&layout(root.path())?, Arc::default(), host()).await?;
            let pairing = enroll(
                &runtime,
                &operator(&client, &id)?,
                sdk::CreatePairingRequest::full(None),
            )
            .await?;
            let session = runtime.activate(&pairing).await?;
            wait_until(&runtime, |_| true).await?;
            assert_eq!(
                session.cancel_turn(TurnId::new(99)?).await,
                Err(RoamieError::CancellationUnavailable.into())
            );
            session
                .enqueue(input(LocalMessageId::new(7)?), vec![])
                .await?;
            let active = wait_until(&runtime, |s| !s.chat.active_trajectories.is_empty()).await?;
            let turn = active.chat.active_trajectories[0].turn_id;
            session.cancel_turn(turn).await?;
            let finished = wait_until(&runtime, |s| s.chat.active_trajectories.is_empty()).await?;
            assert_eq!(active.version.session_id, finished.version.session_id);
            assert_eq!(
                session.cancel_turn(turn).await,
                Err(RoamieError::CancellationUnavailable.into())
            );
            runtime.shutdown().await?;
            Ok(())
        },
    )
    .await
}
