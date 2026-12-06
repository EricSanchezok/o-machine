// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Backend-agnostic conformance suite for [`BlobStore`].

use std::sync::Arc;

use kernel::store::{BLOB_PIN_OWNER_EVENTS, BlobStore};
use kernel::{KernelError, ManualClock};
use proto::event::BlobData;
use proto::{BlobId, Bytes};
use storage::BLOB_ID_PREFIX;

use crate::TestResult;

pub(crate) async fn run(store: Arc<dyn BlobStore>, clock: Arc<ManualClock>) -> TestResult {
    verify_put_head_get_and_range(&store).await?;
    verify_streaming_begin_put(&store).await?;
    verify_atomic_pin_and_toctou_sweep(&store, &clock).await?;
    verify_owner_scoped_pins_and_grace_unpin(&store, &clock).await?;
    Ok(())
}

async fn verify_put_head_get_and_range(store: &Arc<dyn BlobStore>) -> TestResult {
    let payload = b"0123456789abcdef";
    let id = store
        .put(BlobData::new(
            "application/octet-stream",
            Some("sample.bin".to_owned()),
            payload.as_slice(),
        ))
        .await?;
    assert!(id.as_str().starts_with(BLOB_ID_PREFIX));

    // Content-addressed deduplication yields identical `BlobId`.
    let dup = store
        .put(BlobData::new(
            "application/octet-stream",
            None,
            payload.as_slice(),
        ))
        .await?;
    assert_eq!(id, dup);

    let meta = store.head(&id).await?;
    assert_eq!(meta.id, id);
    assert_eq!(meta.size_bytes, 16);
    assert!(!meta.pinned);
    assert_eq!(meta.name.as_deref(), Some("sample.bin"));

    let full = store.get(&id).await?;
    assert_eq!(full.bytes.as_ref(), payload);

    // Range slicing, tail clamp, OOB offset, and zero limit.
    assert_eq!(store.get_range(&id, 4, 4).await?.as_ref(), b"4567");
    assert_eq!(store.get_range(&id, 14, 10).await?.as_ref(), b"ef");
    assert!(store.get_range(&id, 16, 4).await?.is_empty());
    assert!(store.get_range(&id, 999, 4).await?.is_empty());
    assert!(store.get_range(&id, 0, 0).await?.is_empty());

    let missing =
        BlobId::new("sha256:0000000000000000000000000000000000000000000000000000000000000000")?;
    assert!(matches!(
        store.head(&missing).await,
        Err(KernelError::BlobNotFound(_))
    ));
    assert!(matches!(
        store.get(&missing).await,
        Err(KernelError::BlobNotFound(_))
    ));
    assert!(matches!(
        store.get_range(&missing, 0, 8).await,
        Err(KernelError::BlobNotFound(_))
    ));
    Ok(())
}

async fn verify_streaming_begin_put(store: &Arc<dyn BlobStore>) -> TestResult {
    // 1. Multi-chunk streaming upload matches one-shot `put` content digest & bytes.
    let mut writer = store
        .begin_put(
            "application/octet-stream".to_owned(),
            Some("streamed.bin".to_owned()),
            128,
        )
        .await?;
    writer.write_chunk(Bytes::from_static(b"hello ")).await?;
    writer.write_chunk(Bytes::new()).await?;
    writer
        .write_chunk(Bytes::from_static(b"streaming "))
        .await?;
    writer.write_chunk(Bytes::from_static(b"blobs!")).await?;
    let meta = writer.finish().await?;
    assert_eq!(meta.size_bytes, 22);
    assert_eq!(meta.mime, "application/octet-stream");
    assert_eq!(meta.name.as_deref(), Some("streamed.bin"));
    assert!(!meta.pinned);
    assert_eq!(
        store.get(&meta.id).await?.bytes.as_ref(),
        b"hello streaming blobs!"
    );

    // 2. Deduplicating via `begin_put` preserves `pinned = true` on existing blobs.
    store
        .pin(BLOB_PIN_OWNER_EVENTS, std::slice::from_ref(&meta.id))
        .await?;
    let mut dup_writer = store
        .begin_put("application/octet-stream".to_owned(), None, 128)
        .await?;
    dup_writer
        .write_chunk(Bytes::from_static(b"hello streaming blobs!"))
        .await?;
    let dup_meta = dup_writer.finish().await?;
    assert_eq!(dup_meta.id, meta.id);
    assert!(dup_meta.pinned);

    // 3. Exceeding `max_bytes` fails fast mid-stream and leaves nothing committed.
    let mut bounded = store.begin_put("text/plain".to_owned(), None, 8).await?;
    bounded.write_chunk(Bytes::from_static(b"12345")).await?;
    let err = bounded.write_chunk(Bytes::from_static(b"6789")).await;
    assert!(
        matches!(err, Err(KernelError::InvalidArgument(_))),
        "expected InvalidArgument on max_bytes overflow, got {err:?}"
    );
    drop(bounded);

    // 4. Dropping an unfinished writer leaves no blob persisted.
    let abandoned_payload = b"abandoned-stream-only-bytes";
    let expected_absent = storage::content_blob_id(abandoned_payload);
    let mut abandoned = store
        .begin_put("application/octet-stream".to_owned(), None, 1024)
        .await?;
    abandoned
        .write_chunk(Bytes::from_static(abandoned_payload))
        .await?;
    drop(abandoned);
    assert!(matches!(
        store.head(&expected_absent).await,
        Err(KernelError::BlobNotFound(_))
    ));
    Ok(())
}

async fn verify_atomic_pin_and_toctou_sweep(
    store: &Arc<dyn BlobStore>,
    clock: &Arc<ManualClock>,
) -> TestResult {
    let t0 = clock.now_ms();
    let keep_pinned = store
        .put(BlobData::new("text/plain", None, b"pinned-blob".as_slice()))
        .await?;
    let expire_old = store
        .put(BlobData::new(
            "text/plain",
            None,
            b"old-ephemeral".as_slice(),
        ))
        .await?;
    let touched = store
        .put(BlobData::new(
            "text/plain",
            None,
            b"touched-ephemeral".as_slice(),
        ))
        .await?;

    // Empty pin is a no-op; missing ID inside a batch fails atomically without pinning earlier IDs.
    store.pin(BLOB_PIN_OWNER_EVENTS, &[]).await?;
    let missing =
        BlobId::new("sha256:ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff")?;
    assert!(matches!(
        store
            .pin(BLOB_PIN_OWNER_EVENTS, &[keep_pinned.clone(), missing])
            .await,
        Err(KernelError::BlobNotFound(_))
    ));
    assert!(!store.head(&keep_pinned).await?.pinned);

    // Pinning succeeds and survives deduplicated re-`put`.
    store
        .pin(
            BLOB_PIN_OWNER_EVENTS,
            &[keep_pinned.clone(), keep_pinned.clone()],
        )
        .await?;
    assert!(store.head(&keep_pinned).await?.pinned);
    let _ = store
        .put(BlobData::new("text/plain", None, b"pinned-blob".as_slice()))
        .await?;
    assert!(store.head(&keep_pinned).await?.pinned);

    // Advance clock and re-`put` `touched` to refresh its TOCTOU touch timestamp.
    clock.advance_ms(5_000);
    let _ = store
        .put(BlobData::new(
            "text/plain",
            None,
            b"touched-ephemeral".as_slice(),
        ))
        .await?;

    // Exact boundary blob created right at `cutoff_ms` must NOT be swept (strict `< cutoff_ms`).
    let at_cutoff = store
        .put(BlobData::new("text/plain", None, b"at-cutoff".as_slice()))
        .await?;
    let cutoff = t0 + 5_000;

    let removed = store.sweep_expired(cutoff).await?;
    assert!(removed >= 1);
    assert!(matches!(
        store.head(&expire_old).await,
        Err(KernelError::BlobNotFound(_))
    ));
    assert!(store.head(&keep_pinned).await.is_ok());
    assert!(store.head(&touched).await.is_ok());
    assert!(store.head(&at_cutoff).await.is_ok());

    // `delete_unpinned` removes unpinned blobs immediately, refuses pinned blobs, and is idempotent.
    assert!(!store.delete_unpinned(&keep_pinned).await?);
    assert!(store.head(&keep_pinned).await.is_ok());
    assert!(store.delete_unpinned(&touched).await?);
    assert!(matches!(
        store.head(&touched).await,
        Err(KernelError::BlobNotFound(_))
    ));
    assert!(!store.delete_unpinned(&touched).await?);
    Ok(())
}

async fn verify_owner_scoped_pins_and_grace_unpin(
    store: &Arc<dyn BlobStore>,
    clock: &Arc<ManualClock>,
) -> TestResult {
    // Reject empty/whitespace-only owner names across all owner-scoped pin operations.
    assert!(matches!(
        store.pin("  ", &[]).await,
        Err(KernelError::InvalidArgument(_))
    ));
    assert!(matches!(
        store.unpin("", &[]).await,
        Err(KernelError::InvalidArgument(_))
    ));
    assert!(matches!(
        store.clear_pins(" ").await,
        Err(KernelError::InvalidArgument(_))
    ));

    let shared = store
        .put(BlobData::new(
            "text/plain",
            None,
            b"shared-skill-file".as_slice(),
        ))
        .await?;
    let exclusive = store
        .put(BlobData::new(
            "text/plain",
            None,
            b"exclusive-skill-file".as_slice(),
        ))
        .await?;

    let owner_a = "kernel:skill:alpha";
    let owner_b = "kernel:skill:beta";
    store
        .pin(owner_a, &[shared.clone(), exclusive.clone()])
        .await?;
    store.pin(owner_b, std::slice::from_ref(&shared)).await?;
    assert!(store.head(&shared).await?.pinned);
    assert!(store.head(&exclusive).await?.pinned);

    // Advance time well past initial upload so unpinned blobs would expire immediately unless touched.
    clock.advance_ms(10_000);
    let unpin_ts = clock.now_ms();

    // Unpinning `owner_a` releases `exclusive` (refreshing grace timestamp) while preserving `shared`.
    store.clear_pins(owner_a).await?;
    assert!(store.head(&shared).await?.pinned);
    assert!(!store.head(&exclusive).await?.pinned);

    // Grace-window protection: sweeping at `unpin_ts` (strict `< cutoff_ms`) keeps `exclusive` alive!
    let _ = store.sweep_expired(unpin_ts).await?;
    assert!(store.head(&exclusive).await.is_ok());
    assert!(store.head(&shared).await.is_ok());

    // Advancing past grace cutoff reclaims `exclusive` while `shared` stays protected by `owner_b`.
    let _ = store.sweep_expired(unpin_ts + 1).await?;
    assert!(matches!(
        store.head(&exclusive).await,
        Err(KernelError::BlobNotFound(_))
    ));
    assert!(store.head(&shared).await?.pinned);

    // Releasing final owner (`owner_b`) flips `pinned` to false and refreshes `last_touched_at`.
    clock.advance_ms(5_000);
    let final_unpin_ts = clock.now_ms();
    store.unpin(owner_b, std::slice::from_ref(&shared)).await?;
    assert!(!store.head(&shared).await?.pinned);
    let _ = store.sweep_expired(final_unpin_ts).await?;
    assert!(store.head(&shared).await.is_ok());
    let _ = store.sweep_expired(final_unpin_ts + 1).await?;
    assert!(matches!(
        store.head(&shared).await,
        Err(KernelError::BlobNotFound(_))
    ));
    verify_prefix_pin_cleanup(store, clock).await
}

async fn verify_prefix_pin_cleanup(
    store: &Arc<dyn BlobStore>,
    clock: &Arc<ManualClock>,
) -> TestResult {
    // Prefix pin cleanup (`clear_pins_by_prefix`) reclaims remote-skill epoch pins while preserving
    // durable cloud pins and refreshing grace timestamps on blobs dropping to zero pins.
    assert!(matches!(
        store.clear_pins_by_prefix("  ").await,
        Err(KernelError::InvalidArgument(_))
    ));
    let durable_blob = store
        .put(BlobData::new(
            "text/plain",
            None,
            b"durable-shared".as_slice(),
        ))
        .await?;
    let remote_only = store
        .put(BlobData::new("text/plain", None, b"remote-only".as_slice()))
        .await?;
    store
        .pin("kernel:skill:keep", std::slice::from_ref(&durable_blob))
        .await?;
    store
        .pin(
            "kernel:remote_skill:ext:mcp:1",
            &[durable_blob.clone(), remote_only.clone()],
        )
        .await?;
    store
        .pin(
            "kernel:remote_skill:ext:mcp:2",
            std::slice::from_ref(&remote_only),
        )
        .await?;

    clock.advance_ms(8_000);
    let prefix_unpin_ts = clock.now_ms();
    let cleared = store.clear_pins_by_prefix("kernel:remote_skill:").await?;
    assert_eq!(cleared, 3);
    assert!(store.head(&durable_blob).await?.pinned);
    assert!(!store.head(&remote_only).await?.pinned);

    let _ = store.sweep_expired(prefix_unpin_ts).await?;
    assert!(store.head(&remote_only).await.is_ok());
    let _ = store.sweep_expired(prefix_unpin_ts + 1).await?;
    assert!(matches!(
        store.head(&remote_only).await,
        Err(KernelError::BlobNotFound(_))
    ));
    assert!(store.head(&durable_blob).await?.pinned);
    Ok(())
}
