// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! An in-memory operator store. Tests deliver `ConfigChanged` explicitly to exercise
//! the interval between saving preferences and a daemon loading them.

use std::sync::Mutex;

use async_trait::async_trait;
use kernel::{KernelError, Result, gateway::ExtensionSupervisor};
use proto::{ExtensionConfigView, ExtensionId, ExtensionSummary};

pub(super) struct Supervisor {
    pub summary: ExtensionSummary,
    pub config: Mutex<ExtensionConfigView>,
}

impl Supervisor {
    fn current(&self, id: &ExtensionId) -> Result<std::sync::MutexGuard<'_, ExtensionConfigView>> {
        if *id != self.summary.id {
            return Err(KernelError::InvalidArgument("unknown instance".into()));
        }
        self.config
            .lock()
            .map_err(|_| KernelError::InvalidArgument("config lock".into()))
    }
}

#[async_trait]
impl ExtensionSupervisor for Supervisor {
    fn list_supervised(&self) -> Vec<ExtensionSummary> {
        vec![self.summary.clone()]
    }

    fn get_supervised(&self, _: &ExtensionId) -> Option<proto::ExtensionDetail> {
        None
    }

    fn is_supervised(&self, id: &ExtensionId) -> bool {
        self.summary.id == *id
    }

    async fn config_get(&self, id: &ExtensionId) -> Result<ExtensionConfigView> {
        Ok(self.current(id)?.clone())
    }

    async fn config_self(&self, id: &ExtensionId) -> Result<proto::ExtensionConfigSnapshot> {
        let config = self.current(id)?;
        let mut snapshot = proto::ExtensionConfigSnapshot::default();
        snapshot.extension_id = id.to_string();
        snapshot.revision = config.revision;
        snapshot.values.clone_from(&config.effective_values);
        Ok(snapshot)
    }

    async fn config_patch(
        &self,
        patch: proto::ExtensionConfigPatchRequest,
    ) -> Result<proto::ExtensionConfigPatchResult> {
        let mut config = self.current(&patch.id)?;
        assert!(patch.unset.is_empty());
        config
            .schema
            .validate_patch(
                &patch,
                &config.values.keys().cloned().collect(),
                &std::collections::BTreeSet::new(),
            )
            .map_err(KernelError::InvalidArgument)?;
        config.values.extend(patch.set);
        config.effective_values = config
            .schema
            .evaluate(&config.values, &std::collections::BTreeSet::new())
            .effective_values;
        config.revision += 1;
        Ok(proto::ExtensionConfigPatchResult {
            config: config.clone(),
            extension: self.summary.clone(),
            applied: proto::ConfigApplyAction::HotNotified,
        })
    }

    async fn install(
        &self,
        _: proto::ExtensionInstallRequest,
    ) -> Result<proto::ExtensionInstallResult> {
        unsupported()
    }

    async fn remove(&self, _: &ExtensionId, _: bool) -> Result<proto::ExtensionRemoveResult> {
        unsupported()
    }

    async fn set_enabled(
        &self,
        _: &ExtensionId,
        _: bool,
        _: bool,
    ) -> Result<proto::ExtensionSummary> {
        unsupported()
    }

    async fn reload(&self, _: &ExtensionId) -> Result<proto::ExtensionSummary> {
        unsupported()
    }

    async fn rollback(&self, _: &ExtensionId, _: bool) -> Result<proto::ExtensionRollbackResult> {
        unsupported()
    }

    fn dependency_graph(&self) -> Result<proto::ExtensionDependencyGraphView> {
        unsupported()
    }

    fn lockfile(&self) -> Result<proto::ExtensionLockfile> {
        unsupported()
    }

    fn trust_list(&self) -> Result<proto::ExtensionTrustStore> {
        unsupported()
    }

    async fn trust_add(
        &self,
        _: proto::ExtensionTrustAddRequest,
    ) -> Result<proto::TrustedKeyRecord> {
        unsupported()
    }

    async fn trust_remove(&self, _: &str) -> Result<bool> {
        unsupported()
    }

    async fn trust_record_watermark(&self, _: &str, _: u64) -> Result<u64> {
        unsupported()
    }

    async fn config_test(
        &self,
        _: &ExtensionId,
        _: kernel::gateway::ControlContext,
    ) -> Result<proto::ExtensionConfigTestResult> {
        unsupported()
    }
}

fn unsupported<T>() -> Result<T> {
    Err(KernelError::InvalidArgument(
        "The speech fixture only accepts configuration operations".into(),
    ))
}
