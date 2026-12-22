// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use super::{
    end_to_end::{proof, request},
    harness::{Harness, TestResult},
};
use async_trait::async_trait;
use kernel::{KernelError, StoreErrorKind, store::StateStore};
use om_ext_push::{
    client::PushClient,
    contract::{Presence, RegistrationState},
};
use proto::ExtensionConfigSnapshot;
use sdk::ExtensionHandler;
use serde_json::Value;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use storage::StorageBundle;

#[tokio::test]
async fn refreshing_an_origin_leaves_current_devices_authorized() -> TestResult {
    let sleeping = request("https://previous.example", false);
    let app = Harness::with_storage(StorageBundle::in_memory(), Some(sleeping)).await?;
    let phone = PushClient::new(&app.phone, "push")?;
    let current = request(&app.origin, false);
    phone.register(&current).await?;
    let mut config = ExtensionConfigSnapshot::default();
    config
        .values
        .insert("relay_origin".into(), app.origin.clone().into());
    app.service.on_config_changed(Arc::new(config)).await;
    assert_eq!(phone.status().await?.active, 1);
    app.service
        .on_config_changed(Arc::new(ExtensionConfigSnapshot::default()))
        .await;
    assert_eq!(phone.status().await?.active, 0);
    Ok(())
}

#[tokio::test]
async fn verified_registration_recovers_after_a_failed_or_unacknowledged_device_write() -> TestResult
{
    for committed in [false, true] {
        let storage = failing_device_store(Mutation::Set, committed);
        let app = Harness::with_storage(storage, None).await?;
        let phone = PushClient::new(&app.phone, "push")?;
        let current = request(&app.origin, false);
        assert!(phone.register(&current).await.is_err());
        assert_eq!(phone.status().await?.active, 0);
        if committed {
            let other = PushClient::new(&app.other, "push")?;
            assert!(other.register(&current).await.is_err());
            let mut different = current.clone();
            different.installation = om_ext_push::crypto::Secret::generate();
            assert!(phone.register(&different).await.is_err());
            let mut replaced = current.clone();
            replaced.hint_key = om_ext_push::crypto::Secret::generate();
            assert!(phone.register(&replaced).await.is_err());
        }
        assert_eq!(
            phone.register(&current).await?.state,
            RegistrationState::Active
        );
        assert_eq!(phone.status().await?.active, 1);
    }
    Ok(())
}

#[tokio::test]
async fn interrupted_removal_pauses_only_its_owner_until_an_authenticated_retry() -> TestResult {
    for committed in [false, true] {
        let storage = failing_device_store(Mutation::Delete, committed);
        let app = Harness::with_storage(storage, None).await?;
        let phone = PushClient::new(&app.phone, "push")?;
        let other = PushClient::new(&app.other, "push")?;
        let retiring = request(&app.origin, false);
        let sibling = request(&app.origin, false);
        phone.register(&retiring).await?;
        phone.register(&sibling).await?;
        let route = format!("route.v1.{}", retiring.grant.registration.encoded());
        let device = format!(
            "devices.v1.{}",
            retiring.installation.fingerprint().encoded()
        );
        assert!(phone.remove(&proof(&retiring)).await.is_err());
        let status = phone.status().await?;
        assert_eq!((status.active, status.paused), (1, 1));
        assert!(app.driver.secrets().list_keys(None).await?.contains(&route));
        assert!(other.remove(&proof(&retiring)).await.is_err());
        let presence = phone
            .presence(&Presence {
                proof: proof(&retiring),
                foreground: false,
                sequence: 1,
            })
            .await?;
        assert_eq!(presence.state, RegistrationState::Paused);
        assert_eq!(app.driver.state().get(&device).await?.is_none(), committed);
        assert_eq!(
            phone.remove(&proof(&retiring)).await?.state,
            RegistrationState::Removed
        );
        assert!(app.driver.state().get(&device).await?.is_none());
        assert!(!app.driver.secrets().list_keys(None).await?.contains(&route));
        let status = phone.status().await?;
        assert_eq!((status.active, status.paused), (1, 0));
    }
    Ok(())
}

#[derive(PartialEq, Eq)]
enum Mutation {
    Set,
    Delete,
}

fn failing_device_store(operation: Mutation, committed: bool) -> StorageBundle {
    let mut storage = StorageBundle::in_memory();
    storage.state = Arc::new(OneFailedMutation {
        inner: storage.state,
        operation,
        committed,
        failed: AtomicBool::new(false),
    });
    storage
}

struct OneFailedMutation {
    inner: Arc<dyn StateStore>,
    operation: Mutation,
    committed: bool,
    failed: AtomicBool,
}

#[async_trait]
impl StateStore for OneFailedMutation {
    async fn set(&self, key: &str, value: Value) -> kernel::Result<()> {
        if self.operation == Mutation::Set
            && key.contains("devices.v1.")
            && !self.failed.swap(true, Ordering::SeqCst)
        {
            if self.committed {
                self.inner.set(key, value).await?;
            }
            return Err(KernelError::store(
                StoreErrorKind::Internal,
                "test device write interrupted",
            ));
        }
        self.inner.set(key, value).await
    }
    async fn get(&self, key: &str) -> kernel::Result<Option<Value>> {
        self.inner.get(key).await
    }
    async fn delete(&self, key: &str) -> kernel::Result<()> {
        if self.operation == Mutation::Delete
            && key.contains("devices.v1.")
            && !self.failed.swap(true, Ordering::SeqCst)
        {
            if self.committed {
                self.inner.delete(key).await?;
            }
            return Err(KernelError::store(
                StoreErrorKind::Internal,
                "test device deletion interrupted",
            ));
        }
        self.inner.delete(key).await
    }
    async fn scan_after(
        &self,
        prefix: &str,
        after: Option<&str>,
        limit: usize,
    ) -> kernel::Result<Vec<(String, Value)>> {
        self.inner.scan_after(prefix, after, limit).await
    }
    async fn compare_and_set(
        &self,
        key: &str,
        expected: Option<&Value>,
        next: Value,
    ) -> kernel::Result<bool> {
        self.inner.compare_and_set(key, expected, next).await
    }
}
