// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A stable rejection saves source reads. A transient read failure must never do so.

use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};

use async_trait::async_trait;
use gateway::{BlobPreview, GatewayError, ServerConfig};
use kernel::{
    KernelError, StoreErrorKind,
    store::{BlobMeta, BlobStore, BlobWriter},
};
use proto::{BlobId, event::BlobData};
use storage::StorageBundle;

use crate::{
    TestResult,
    harness::{GatewayTestRig, TOKEN_CONTROL},
};

struct CountedBlobs {
    inner: Arc<dyn BlobStore>,
    reads: AtomicUsize,
    fail_next: AtomicBool,
}

#[async_trait]
impl BlobStore for CountedBlobs {
    async fn put(&self, data: BlobData) -> kernel::Result<BlobId> {
        self.inner.put(data).await
    }
    async fn begin_put(
        &self,
        mime: String,
        name: Option<String>,
        max_bytes: u64,
    ) -> kernel::Result<Box<dyn BlobWriter>> {
        self.inner.begin_put(mime, name, max_bytes).await
    }
    async fn get(&self, id: &BlobId) -> kernel::Result<BlobData> {
        self.reads.fetch_add(1, Ordering::Relaxed);
        if self.fail_next.swap(false, Ordering::Relaxed) {
            return Err(KernelError::store(
                StoreErrorKind::Internal,
                "temporary store failure",
            ));
        }
        self.inner.get(id).await
    }
    async fn head(&self, id: &BlobId) -> kernel::Result<BlobMeta> {
        self.inner.head(id).await
    }
    async fn pin(&self, owner: &str, ids: &[BlobId]) -> kernel::Result<()> {
        self.inner.pin(owner, ids).await
    }
    async fn unpin(&self, owner: &str, ids: &[BlobId]) -> kernel::Result<u64> {
        self.inner.unpin(owner, ids).await
    }
    async fn clear_pins(&self, owner: &str) -> kernel::Result<u64> {
        self.inner.clear_pins(owner).await
    }
    async fn clear_pins_by_prefix(&self, owner_prefix: &str) -> kernel::Result<u64> {
        self.inner.clear_pins_by_prefix(owner_prefix).await
    }
    async fn delete_unpinned(&self, id: &BlobId) -> kernel::Result<bool> {
        self.inner.delete_unpinned(id).await
    }
    async fn sweep_expired(&self, cutoff_ms: i64) -> kernel::Result<u64> {
        self.inner.sweep_expired(cutoff_ms).await
    }
}

#[tokio::test]
async fn unsupported_images_are_cached_only_after_a_complete_authorized_read() -> TestResult {
    let mut storage = StorageBundle::in_memory();
    let blobs = Arc::new(CountedBlobs {
        inner: storage.blobs,
        reads: AtomicUsize::new(0),
        fail_next: AtomicBool::new(false),
    });
    storage.blobs = blobs.clone();
    let rig = GatewayTestRig::start_with_storage(ServerConfig::default(), storage).await?;
    let client = rig.client(TOKEN_CONTROL)?;
    let api = client.blobs();
    let id = api
        .upload(BlobData::new("image/png", None, vec![1, 2, 3]))
        .await?
        .id;
    blobs.fail_next.store(true, Ordering::Relaxed);
    let size = BlobPreview::Thumbnail;
    assert!(api.download_preview(&id, size).await.is_err());
    let reads = blobs.reads.load(Ordering::Relaxed);
    for _ in 0..3 {
        assert!(api.download_preview(&id, size).await?.is_none());
    }
    assert_eq!(blobs.reads.load(Ordering::Relaxed), reads + 1);
    let unauthorized = rig
        .client("invalid")?
        .blobs()
        .download_preview(&id, size)
        .await;
    assert!(matches!(unauthorized, Err(GatewayError::Unauthorized(_))));
    assert!(blobs.delete_unpinned(&id).await?);
    assert!(matches!(
        api.download_preview(&id, size).await,
        Err(GatewayError::NotFound(_))
    ));
    Ok(())
}
