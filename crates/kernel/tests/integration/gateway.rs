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

    let upload = |mime: &'static str, bytes: &'static [u8]| {
        let gw = &h.kernel.gateway;
        async move {
            gw.upload_blob(
                "tok-cli-full",
                BlobData::new(mime, None, Bytes::from_static(bytes)),
            )
            .await
        }
    };
    let user_img = upload("image/png", b"img-bytes-1").await?;
    let extra_img = upload("image/jpeg", b"img-bytes-2").await?;
    let report_pdf = upload("application/pdf", b"pdf-bytes").await?;

    let send_parts = vec![
        Part::blob(extra_img.clone(), "image/jpeg", None),
        Part::blob(user_img.clone(), "image/png", None),
        Part::blob(extra_img.clone(), "image/jpeg", None),
    ];
    for _ in 0..2 {
        h.kernel
            .gateway
            .handle_client_frame(
                &cli_session,
                ClientFrame::Send {
                    idempotency_key: "idem-attach-1".to_owned(),
                    parts: send_parts.clone(),
                    source: cli_src.clone(),
                },
            )
            .await?;
    }
    let mut expected_sorted = vec![user_img, extra_img];
    expected_sorted.sort();
    assert_eq!(h.blobs.pin_calls().first(), Some(&expected_sorted));
    assert!(!h.blobs.is_pinned(&report_pdf));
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn control_plane_returns_structured_error_codes_and_retryability() -> TestResult {
    let h = TestHarness::with_config(KernelConfig::default());
    let admin_id = SourceId::new("cli:admin")?;
    h.kernel
        .gateway
        .set_token("tok-admin", TokenPolicy::full(admin_id));

    let missing_job_resp = h
        .kernel
        .gateway
        .handle_control(
            "tok-admin",
            ControlRequest {
                op: "job.cancel".to_owned(),
                payload: json!({ "job_id": "job_999999" }),
            },
        )
        .await?;
    assert!(!missing_job_resp.ok);
    assert_eq!(missing_job_resp.payload["code"], json!("job_not_found"));
    assert_eq!(missing_job_resp.payload["retryable"], json!(false));
    assert!(
        missing_job_resp.payload["message"]
            .as_str()
            .is_some_and(|m| m.contains("job_999999"))
    );

    let bad_op_resp = h
        .kernel
        .gateway
        .handle_control(
            "tok-admin",
            ControlRequest {
                op: "unknown.op".to_owned(),
                payload: json!({}),
            },
        )
        .await?;
    assert!(!bad_op_resp.ok);
    assert_eq!(bad_op_resp.payload["code"], json!("invalid_argument"));
    assert_eq!(bad_op_resp.payload["retryable"], json!(false));
    Ok(())
}
