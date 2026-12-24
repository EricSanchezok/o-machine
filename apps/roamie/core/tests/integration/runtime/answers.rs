// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use super::{bots, enroll, host, open, operator, wait_until};
use crate::{
    harness::{TestResult, with_gateway},
    local_storage::{database_path, layout},
};
use o_machine_roamie_core::{
    contract::{bot::BotRow, chat::ChatPart, lifecycle::NetworkState},
    runtime::RuntimeError,
};
use om_ext_ui::{
    client::{AnswerRequest, Interaction},
    contract::Answer,
};
use proto::{control::BotSpawnRequest, event::Part};
use sdk::CreatePairingRequest;
use serde_json::json;
use std::sync::Arc;

#[tokio::test]
async fn a_bot_answer_works_offline_and_edits_belong_to_its_original_pairing() -> TestResult {
    with_gateway(|client, id| async move {
        let root = tempfile::tempdir()?;
        let dirs = layout(root.path())?;
        let admin = operator(&client, &id)?;
        let runtime = open(&dirs, Arc::default(), host()).await?;
        let pairing = enroll(&runtime, &admin, CreatePairingRequest::full(None)).await?;
        let session = runtime.activate(&pairing).await?;
        wait_until(&runtime, |_| true).await?;

        let document = Answer::compile(
            r#"<TextInput id="note" label="Note"/><Continue message="Save {note}"/>"#,
            vec![],
        )?
        .document(vec![])?;
        let reference = admin.blobs().upload_presentation(&document).await?;
        let mut spawn = BotSpawnRequest::new("notebook", "Take notes");
        spawn.parts = Some(vec![
            Part::text("Edit this note"),
            reference.clone().into_part(),
        ]);
        let bot = admin.bots().spawn(&spawn).await?;
        let mut thread = session.open_bot(bot.id.clone()).await?;
        let timeline = bots::ready(&mut thread)
            .await?
            .timeline
            .ok_or("missing timeline")?;
        assert!(matches!(timeline.rows().first(), Some(BotRow::Message {
            parts: [ChatPart::Text {..}, ChatPart::Presentation {document_id}], ..
        }) if *document_id == reference.blob_id));
        let request = |edit: bool| AnswerRequest {
            thread: format!("bot/{}", bot.id),
            event_id: "1".into(),
            document_id: reference.blob_id.clone(),
            revision: edit.then(|| "0".into()),
            interaction: edit.then(|| Interaction::Change {
                id: "note".into(),
                value: json!("locally"),
            }),
        };
        let view = session.interactive_answer(request(false)).await?;
        assert_eq!(view.revision, "0");
        let mut offline = host();
        offline.network = NetworkState::Offline;
        runtime.update_host(offline).await?;
        let view = session.interactive_answer(request(true)).await?;
        assert_eq!(view.elements[1]["message"], "Save locally");
        assert!(session.interactive_answer(request(true)).await.is_err());

        // A transient network failure rotates the generation. Even if the
        // next transport is still unavailable we can keep working locally.
        let reopened = runtime.activate(&pairing).await?;
        assert!(session.interactive_answer(request(false)).await.is_err());
        assert_eq!(
            reopened.interactive_answer(request(false)).await?.revision,
            "1"
        );
        assert!(reopened.interactive_answer(request(true)).await.is_err());
        runtime.update_host(host()).await?;
        wait_until(&runtime, |_| true).await?;
        let db = rusqlite::Connection::open(database_path(root.path()))?;
        let count = || {
            db.query_row("SELECT count(*) FROM answer_choices", [], |row| {
                row.get::<_, i64>(0)
            })
        };
        assert_eq!(count()?, 1);
        assert_eq!(
            runtime.remove_pairing(&pairing).await?,
            o_machine_roamie_core::storage::RemovalStatus::Complete
        );
        assert_eq!(count()?, 0);
        let data = enroll(&runtime, &admin, CreatePairingRequest::data_only(None)).await?;
        let restricted = runtime.activate(&data).await?;
        assert!(matches!(
            restricted.interactive_answer(request(false)).await,
            Err(RuntimeError::PermissionDenied)
        ));
        runtime.shutdown().await?;
        Ok(())
    })
    .await
}
