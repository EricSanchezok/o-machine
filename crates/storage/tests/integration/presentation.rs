// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Race, integrity and restart checks on SQLite and the real filesystem blob store.

use std::sync::Arc;
use std::time::Duration;

use kernel::bot::BotSender;
use kernel::store::{BlobStore, Timeline};
use kernel::{Kernel, KernelConfig, ManualClock};
use proto::event::{BlobData, Part, Priority, Source};
use proto::{BlobId, Map, Presentation, PresentationDocument, SourceId};
use serde_json::json;
use storage::{SqliteFsConfig, SqliteFsStorage};
use tempfile::tempdir;

use crate::TestResult;
use crate::oracle::ScriptedOracle;

fn open_kernel(storage: &SqliteFsStorage, clock: &Arc<ManualClock>) -> Kernel {
    Kernel::with_clock(
        KernelConfig {
            default_model: "fg-smoke".into(),
            ephemeral_blob_ttl: Duration::from_secs(60),
            ..Default::default()
        },
        Arc::clone(clock) as _,
        storage
            .bundle()
            .into_kernel_deps(Arc::new(ScriptedOracle::new(vec![]))),
    )
}

async fn store_chart(
    blobs: &dyn BlobStore,
    assets: Vec<BlobId>,
) -> Result<(PresentationDocument, Presentation), Box<dyn std::error::Error + Send + Sync>> {
    let document = PresentationDocument {
        version: 1,
        format: "chart".into(),
        assets,
        content: Map::from_iter([("points".into(), json!([3, 4, 5]))]),
    };
    let reference = Presentation {
        version: document.version,
        format: document.format.clone(),
        blob_id: blobs.put(document.to_blob()?).await?,
    };
    Ok((document, reference))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pending_presentation_survives_reopen_recovery_and_sweep_without_its_producer() -> TestResult
{
    let dir = tempdir()?;
    let clock = Arc::new(ManualClock::new(1_700_000_000_000));
    let storage =
        SqliteFsStorage::open_with_clock(SqliteFsConfig::in_data_dir(dir.path()), clock.clone())
            .await?;
    let blobs = storage.bundle().blobs;
    let asset = blobs
        .put(BlobData::new("image/png", None, b"asset".as_slice()))
        .await?;
    let unused = blobs
        .put(BlobData::new("text/plain", None, b"unused".as_slice()))
        .await?;
    let (document, reference) = store_chart(blobs.as_ref(), vec![asset.clone()]).await?;
    let source = Source::new(SourceId::new("cli:chart")?, "cli");
    let parts = vec![
        Part::text("Values 3, 4 and 5"),
        reference.clone().into_part(),
    ];
    let kernel = open_kernel(&storage, &clock);
    let outcome = kernel
        .gateway()
        .submit_trigger(
            Priority::High,
            source,
            parts.clone(),
            None,
            Some("chart".into()),
        )
        .await?;
    let event_id = outcome.event().id;
    kernel.shutdown();
    drop(kernel);
    drop(blobs);
    storage.shutdown().await?;
    drop(storage);

    clock.advance_ms(120_000);
    let reopened =
        SqliteFsStorage::open_with_clock(SqliteFsConfig::in_data_dir(dir.path()), clock.clone())
            .await?;
    let recovered = open_kernel(&reopened, &clock);
    recovered.recover().await?;
    recovered.sweep_expired_blobs().await?;
    let bundle = reopened.bundle();
    assert!(bundle.blobs.head(&unused).await.is_err());
    assert!(bundle.blobs.head(&asset).await?.pinned);
    let blob = bundle.blobs.get(&reference.blob_id).await?;
    assert_eq!(PresentationDocument::from_blob(&blob)?, document);
    let channel = bundle
        .events
        .list_since(Timeline::Channel("cli:chart"), 0, 2)
        .await?;
    assert_eq!(channel.len(), 1);
    assert_eq!(channel[0].id, event_id);
    assert_eq!(channel[0].kind.message_parts(), parts);
    tokio::time::timeout(Duration::from_secs(5), recovered.step()).await??;
    let foreground = bundle.events.list_since(Timeline::Foreground, 0, 8).await?;
    assert_eq!(
        Presentation::from_message(foreground[0].kind.message_parts())?,
        Some(reference)
    );
    recovered.shutdown();
    reopened.shutdown().await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn concurrent_alternatives_pin_only_the_winner_and_never_release_shared_assets() -> TestResult
{
    let dir = tempdir()?;
    let clock = Arc::new(ManualClock::new(1_700_000_000_000));
    let storage =
        SqliteFsStorage::open_with_clock(SqliteFsConfig::in_data_dir(dir.path()), clock.clone())
            .await?;
    let blobs = storage.bundle().blobs;
    let kernel = open_kernel(&storage, &clock);
    let shared = blobs
        .put(BlobData::new("text/plain", None, b"shared".as_slice()))
        .await?;
    let extra = blobs
        .put(BlobData::new("text/plain", None, b"extra".as_slice()))
        .await?;
    let (_, first) = store_chart(blobs.as_ref(), vec![shared.clone()]).await?;
    let (_, second) = store_chart(blobs.as_ref(), vec![shared.clone(), extra.clone()]).await?;
    let gateway = kernel.gateway();
    let source = Source::new(SourceId::new("cli:concurrent")?, "cli");
    let submit = |reference: &Presentation| {
        let parts = vec![Part::text("Summary"), reference.clone().into_part()];
        gateway.submit_trigger(
            Priority::Normal,
            source.clone(),
            parts,
            None,
            Some("concurrent".into()),
        )
    };
    let (left, right) = tokio::try_join!(submit(&first), submit(&second))?;
    assert_ne!(left.is_duplicate(), right.is_duplicate());
    assert_eq!(left.event(), right.event());
    let winner =
        Presentation::from_message(left.event().kind.message_parts())?.ok_or("missing winner")?;
    let loser = if winner == first { &second } else { &first };
    assert!(blobs.head(&winner.blob_id).await?.pinned);
    assert!(!blobs.head(&loser.blob_id).await?.pinned);
    assert_eq!(blobs.head(&extra).await?.pinned, winner == second);

    // Rejected admission must release its own hold without releasing another message's pin.
    let absent = proto::BotId::new("absent")?;
    let parts = vec![Part::text("Check"), loser.clone().into_part()];
    let error = kernel
        .bots()
        .talk(
            &BotSender::foreground(),
            &absent,
            parts,
            Priority::Normal,
            None,
        )
        .await;
    assert!(matches!(error, Err(kernel::KernelError::BotNotFound(_))));
    assert!(blobs.head(&shared).await?.pinned);
    assert!(blobs.head(&winner.blob_id).await?.pinned);
    assert!(!blobs.head(&loser.blob_id).await?.pinned);
    kernel.shutdown();
    storage.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn a_replaced_document_cannot_change_which_assets_are_retained() -> TestResult {
    let dir = tempdir()?;
    let clock = Arc::new(ManualClock::new(1_700_000_000_000));
    let storage =
        SqliteFsStorage::open_with_clock(SqliteFsConfig::in_data_dir(dir.path()), clock.clone())
            .await?;
    let blobs = storage.bundle().blobs;
    let kernel = open_kernel(&storage, &clock);
    let original = blobs
        .put(BlobData::new("text/plain", None, b"original".as_slice()))
        .await?;
    let other = blobs
        .put(BlobData::new("text/plain", None, b"other".as_slice()))
        .await?;
    let (mut document, reference) = store_chart(blobs.as_ref(), vec![original.clone()]).await?;
    // Same length and valid schema. Only verification against the content address detects this.
    document.assets = vec![other.clone()];
    let path = storage.cas().blob_path(&reference.blob_id)?;
    std::fs::write(path, document.to_blob()?.bytes)?;
    let result = kernel
        .gateway()
        .submit_trigger(
            Priority::Normal,
            Source::new(SourceId::new("cli:integrity")?, "cli"),
            vec![Part::text("Chart"), reference.clone().into_part()],
            None,
            None,
        )
        .await;
    assert!(matches!(
        result,
        Err(kernel::KernelError::InvalidArgument(_))
    ));
    for id in [original, other, reference.blob_id] {
        assert!(!blobs.head(&id).await?.pinned);
    }
    assert!(
        storage
            .bundle()
            .events
            .list_since(Timeline::Channel("cli:integrity"), 0, 1)
            .await?
            .is_empty()
    );
    kernel.shutdown();
    storage.shutdown().await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn recovery_clears_abandoned_inbox_presentation_pins_while_preserving_event_pins()
-> TestResult {
    let dir = tempdir()?;
    let clock = Arc::new(ManualClock::new(1_700_000_000_000));
    let storage =
        SqliteFsStorage::open_with_clock(SqliteFsConfig::in_data_dir(dir.path()), clock.clone())
            .await?;
    let blobs = storage.bundle().blobs;
    let kernel = open_kernel(&storage, &clock);

    let durable_asset = blobs
        .put(BlobData::new(
            "image/png",
            None,
            b"durable-asset".as_slice(),
        ))
        .await?;
    let (_, durable_ref) = store_chart(blobs.as_ref(), vec![durable_asset.clone()]).await?;

    let abandoned_asset = blobs
        .put(BlobData::new(
            "image/png",
            None,
            b"abandoned-asset".as_slice(),
        ))
        .await?;
    let (_, abandoned_ref) = store_chart(blobs.as_ref(), vec![abandoned_asset.clone()]).await?;

    // Persist a real channel event so `kernel:events` owns `durable_ref` + `durable_asset`.
    kernel
        .gateway()
        .submit_trigger(
            Priority::Normal,
            Source::new(SourceId::new("cli:recover-pins")?, "cli"),
            vec![Part::text("Durable chart"), durable_ref.clone().into_part()],
            None,
            Some("durable-chart".into()),
        )
        .await?;

    // Simulate a crash that left an abandoned `kernel:inbox_presentation:*` reservation holding
    // both an uncommitted presentation and a shared durable asset.
    blobs
        .pin(
            "kernel:inbox_presentation:0123456789abcdef0123456789abcdef",
            &[
                abandoned_ref.blob_id.clone(),
                abandoned_asset.clone(),
                durable_asset.clone(),
            ],
        )
        .await?;
    assert!(blobs.head(&abandoned_ref.blob_id).await?.pinned);
    assert!(blobs.head(&abandoned_asset).await?.pinned);

    kernel.shutdown();
    drop(kernel);
    drop(blobs);
    storage.shutdown().await?;
    drop(storage);

    let reopened =
        SqliteFsStorage::open_with_clock(SqliteFsConfig::in_data_dir(dir.path()), clock.clone())
            .await?;
    let recovered = open_kernel(&reopened, &clock);
    recovered.recover().await?;

    // Advance past ephemeral TTL after recovery refreshes unpinned grace timestamps.
    clock.advance_ms(120_000);
    let swept = recovered.sweep_expired_blobs().await?;
    assert!(swept >= 2);

    let bundle = reopened.bundle();
    assert!(bundle.blobs.head(&abandoned_ref.blob_id).await.is_err());
    assert!(bundle.blobs.head(&abandoned_asset).await.is_err());
    assert!(bundle.blobs.head(&durable_ref.blob_id).await?.pinned);
    assert!(bundle.blobs.head(&durable_asset).await?.pinned);

    recovered.shutdown();
    reopened.shutdown().await?;
    Ok(())
}
