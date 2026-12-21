// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use super::{Device, Reader, TestResult, connected, enroll, with_gateway};
use o_machine_roamie_ffi::{
    FailureCode, MediaCancellation, SessionHandle,
    types::{BotInstructionReceipt, MessageAttachment, MessageDraft, NetworkState, UploadedBlob},
};
use std::sync::Mutex;

async fn share_note(session: &SessionHandle, recipient: &str) -> TestResult<UploadedBlob> {
    let upload = |token| {
        session.upload_bot_attachment(
            "text/plain".into(),
            Some("note.txt".into()),
            4,
            Box::new(Reader(Mutex::new(b"note".to_vec()))),
            token,
        )
    };
    let cancelled = MediaCancellation::new();
    cancelled.cancel();
    assert_eq!(
        upload(cancelled)
            .await
            .err()
            .ok_or("cancelled upload")?
            .failure()
            .code,
        FailureCode::OperationCancelled
    );
    let blob = upload(MediaCancellation::new()).await?;
    let shared = || MessageDraft {
        text: "shared note".into(),
        attachments: vec![MessageAttachment::Uploaded { blob: blob.clone() }],
    };
    assert!(
        session
            .send_bot_share(format!("bot:{recipient}"), "81".into(), shared())
            .await
            .is_err()
    );
    for outcome in [
        BotInstructionReceipt::Enqueued,
        BotInstructionReceipt::AlreadyAccepted,
    ] {
        assert_eq!(
            session
                .send_bot_share(recipient.to_owned(), "81".into(), shared())
                .await?,
            outcome
        );
    }
    Ok(blob)
}

#[tokio::test]
async fn sharing_to_another_bot_preserves_the_live_thread_and_both_editors() -> TestResult {
    with_gateway(|client, id| async move {
        let device = Device::new()?;
        let (runtime, _) = device.open(NetworkState::Online).await?;
        let pairing = enroll(&runtime, &client, &id).await?;
        let session = connected(&runtime, pairing).await?;
        let instance = session.pairing_instance_id().await?;
        let first = session
            .spawn_bot("first".into(), "write".into())
            .await?
            .bot_id;
        let other = session
            .spawn_bot("other".into(), "edit".into())
            .await?
            .bot_id;
        let mut revisions = Vec::new();
        for bot in [&first, &other] {
            let recipient = Some(bot.clone());
            let empty = runtime
                .open_composition(instance.clone(), recipient.clone())
                .await?;
            revisions.push(
                runtime
                    .save_composition(
                        instance.clone(),
                        recipient,
                        empty.revision,
                        "private draft".into(),
                        None,
                    )
                    .await?,
            );
        }
        let visible = session.open_bot(first.clone()).await?;
        let cursor = visible.subscribe();
        let blob = share_note(&session, &other).await?;
        assert_eq!(cursor.latest().await?.bot_id, first);
        assert_eq!(
            visible.rename("still observing".into()).await?.bot_id,
            first
        );
        for (bot, revision) in [&first, &other].into_iter().zip(&revisions) {
            let draft = runtime
                .open_composition(instance.clone(), Some(bot.clone()))
                .await?;
            assert_eq!(&draft.revision, revision);
            assert_eq!(draft.content.text, "private draft");
            assert!(!draft.awaiting_receipt);
        }
        // A confirmed editor submission can finish after leaving its view. It
        // must not retarget the currently visible editor or accept a stale key.
        visible.leave();
        let next = session.open_bot(other.clone()).await?;
        assert!(
            session
                .send_bot_composition(other.clone(), revisions[0].clone(), vec![])
                .await
                .is_err()
        );
        assert_eq!(
            session
                .send_bot_composition(first.clone(), revisions[0].clone(), vec![blob])
                .await?,
            BotInstructionReceipt::Enqueued
        );
        assert!(
            runtime
                .open_composition(instance.clone(), Some(first))
                .await?
                .content
                .text
                .is_empty()
        );
        assert_eq!(
            runtime
                .open_composition(instance, Some(other.clone()))
                .await?
                .revision,
            revisions[1]
        );
        assert_eq!(next.subscribe().latest().await?.bot_id, other);
        runtime.shutdown().await?;
        assert!(
            session
                .send_bot_share(
                    other,
                    "82".into(),
                    MessageDraft {
                        text: "late".into(),
                        ..MessageDraft::default()
                    }
                )
                .await
                .is_err()
        );
        Ok(())
    })
    .await
}
