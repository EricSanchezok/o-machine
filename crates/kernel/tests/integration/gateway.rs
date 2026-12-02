// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `Gateway` token plane authorization, anti-spoofing, idempotent `ClientFrame::Send`,
//! strict pin-before-append ordering, and proactive cross-channel `send`.

use kernel::engine::{DataSession, TokenPolicy};
use kernel::{KernelConfig, KernelError};
use proto::event::{BlobData, Part, Source};
use proto::wire::{ClientFrame, ControlRequest, ServerFrame};
use proto::{Bytes, SourceId};
use serde_json::json;

use crate::TestResult;
use crate::harness::{ScriptedStep, TestHarness, call_turn, drain_channel, text_turn};

async fn assert_gateway_auth_guards(
    h: &TestHarness,
    cli_session: &DataSession,
    cli_src: &Source,
    feishu_src: &Source,
) {
    assert!(matches!(
        h.kernel
            .gateway
            .connect_data("tok-feishu-data", cli_src.clone()),
        Err(KernelError::Unauthorized(_))
    ));
    assert!(matches!(
        h.kernel
            .gateway
            .handle_control(
                "tok-feishu-data",
                ControlRequest {
                    op: "status".to_owned(),
                    payload: json!({})
                }
            )
            .await,
        Err(KernelError::Unauthorized(_))
    ));
    let spoof = h
        .kernel
        .gateway
        .handle_client_frame(
            cli_session,
            ClientFrame::Send {
                idempotency_key: "spoof".to_owned(),
                parts: vec![Part::text("x")],
                source: feishu_src.clone(),
            },
        )
        .await;
    assert!(matches!(spoof, Err(KernelError::Unauthorized(_))));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn auth_idempotency_pin_before_append_and_proactive_send() -> TestResult {
    let h = TestHarness::with_config(KernelConfig::default());
    let cli_id = SourceId::new("cli:mac")?;
    let feishu_id = SourceId::new("feishu:work")?;
    let cli_src = Source::new(cli_id.clone(), "cli");
    let feishu_src = Source::new(feishu_id.clone(), "im");

    h.kernel
        .gateway
        .set_token("tok-cli-full", TokenPolicy::full(cli_id));
    h.kernel
        .gateway
        .set_token("tok-feishu-data", TokenPolicy::data_only(feishu_id.clone()));

    let (cli_session, mut cli_rx) = h
        .kernel
        .gateway
        .connect_data("tok-cli-full", cli_src.clone())?;
    let (_feishu_session, mut feishu_rx) = h
        .kernel
        .gateway
        .connect_data("tok-feishu-data", feishu_src.clone())?;

    assert_gateway_auth_guards(&h, &cli_session, &cli_src, &feishu_src).await;

    let user_img = h
        .kernel
        .gateway
        .upload_blob(
            "tok-cli-full",
            BlobData::new("image/png", None, Bytes::from_static(b"img-bytes")),
        )
        .await?;
    let report_pdf = h
        .kernel
        .gateway
        .upload_blob(
            "tok-cli-full",
            BlobData::new("application/pdf", None, Bytes::from_static(b"pdf-bytes")),
        )
        .await?;

    for _ in 0..2 {
        h.kernel
            .gateway
            .handle_client_frame(
                &cli_session,
                ClientFrame::Send {
                    idempotency_key: "idem-attach-1".to_owned(),
                    parts: vec![Part::blob(user_img.clone(), "image/png", None)],
                    source: cli_src.clone(),
                },
            )
            .await?;
    }
    assert!(h.blobs.is_pinned(&user_img));
    assert_eq!(h.kernel.inbox.len(), 1);
    let acks: Vec<u64> = drain_channel(&mut cli_rx)
        .into_iter()
        .filter_map(|f| match f {
            ServerFrame::Ack { event_id, .. } => Some(event_id),
            _ => None,
        })
        .collect();
    assert_eq!(acks.len(), 2);
    assert_eq!(acks[0], acks[1]);

    for turn in [
        call_turn(
            "c_send",
            "send",
            json!({
                "target": feishu_src,
                "parts": [{ "type": "blob", "id": report_pdf, "mime": "application/pdf" }]
            }),
        ),
        text_turn("Delivered."),
    ] {
        h.oracle.push_step(
            "foreground",
            ScriptedStep::Immediate {
                text_chunks: Vec::new(),
                turn,
                output_tokens: 8,
            },
        );
    }

    h.kernel.step().await?;
    assert!(h.blobs.is_pinned(&report_pdf));
    assert!(drain_channel(&mut feishu_rx).iter().any(|f| matches!(
        f,
        ServerFrame::Event { event } if event.source.as_ref().map(|s| &s.id) == Some(&feishu_id)
    )));
    Ok(())
}
