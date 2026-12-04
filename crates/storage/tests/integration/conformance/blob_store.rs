// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Backend-agnostic conformance suite for [`BlobStore`].

use std::sync::Arc;

use kernel::store::BlobStore;
use kernel::{KernelError, ManualClock};
use proto::BlobId;
use proto::event::BlobData;
use storage::BLOB_ID_PREFIX;

use crate::TestResult;

pub(crate) async fn run(store: Arc<dyn BlobStore>, clock: Arc<ManualClock>) -> TestResult {
    verify_put_head_get_and_range(&store).await?;
    verify_atomic_pin_and_toctou_sweep(&store, &clock).await?;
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
    store.pin(&[]).await?;
    let missing =
        BlobId::new("sha256:ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff")?;
    assert!(matches!(
        store.pin(&[keep_pinned.clone(), missing]).await,
        Err(KernelError::BlobNotFound(_))
    ));
    assert!(!store.head(&keep_pinned).await?.pinned);

    // Pinning succeeds and survives deduplicated re-`put`.
    store
        .pin(&[keep_pinned.clone(), keep_pinned.clone()])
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
