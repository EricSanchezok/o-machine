// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Serialize work within one browser instance. Never await a backend call under the session table lock.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

use sdk::CancelToken;
use tokio::sync::{Mutex, OwnedMutexGuard};
use tracing::warn;

use super::{
    IdleSweepReport, InstanceEntry, InstanceKey, OwnedTab, SessionManager, SessionTable,
    remove_tab_from_table,
};
use crate::contract::{BrowserError, Result};

pub(super) struct InstanceGuard(OwnedMutexGuard<Instant>);

impl Drop for InstanceGuard {
    fn drop(&mut self) {
        *self.0 = Instant::now();
    }
}

pub(super) struct LockedTab {
    pub(super) tab: OwnedTab,
    _instance: InstanceGuard,
}

impl SessionTable {
    pub(super) fn remove_instance(&mut self, key: &InstanceKey) -> Option<InstanceEntry> {
        let entry = self.instances.remove(key)?;
        let tabs: Vec<_> = self
            .tabs
            .values()
            .filter(|tab| tab.instance_key == *key)
            .map(|tab| tab.tab_id.clone())
            .collect();
        for tab_id in tabs {
            remove_tab_from_table(self, &tab_id);
        }
        Some(entry)
    }
}

impl SessionManager {
    pub(super) async fn ensure_instance(
        &self,
        key: &InstanceKey,
        cancel: &CancelToken,
    ) -> Result<InstanceEntry> {
        if let Some(entry) = self.read_table().instances.get(key) {
            return Ok(entry.clone());
        }

        let _start_guard = self.instance_start_lock.lock().await;
        if let Some(entry) = self.read_table().instances.get(key) {
            return Ok(entry.clone());
        }

        if let InstanceKey::Isolated(_) = key {
            let running_iso = self
                .read_table()
                .instances
                .keys()
                .filter(|k| matches!(k, InstanceKey::Isolated(_)))
                .count();
            if running_iso >= self.config.limits.max_ephemeral_instances {
                return Err(BrowserError::LimitExceeded(format!(
                    "maximum concurrent isolated ephemeral browser instances ({}) reached",
                    self.config.limits.max_ephemeral_instances
                )));
            }
        }

        let started = match key {
            InstanceKey::EphemeralPool | InstanceKey::Isolated(_) => {
                self.backend.start_instance(None, cancel).await?
            }
            InstanceKey::Profile(name) => self.backend.start_instance(Some(name), cancel).await?,
            InstanceKey::Attached => {
                let cdp_url = self.config.attach_cdp_url.as_deref().ok_or_else(|| {
                    BrowserError::InvalidArgument("attach_cdp_url is not configured".to_owned())
                })?;
                self.backend.attach_cdp(cdp_url, cancel).await?
            }
        };

        let entry = InstanceEntry {
            instance_id: started.id,
            last_used: Arc::new(Mutex::new(Instant::now())),
        };
        let mut table = self.write_table();
        if let InstanceKey::Profile(name) = key {
            table.known_profiles.insert(name.clone());
        }
        table.instances.insert(key.clone(), entry.clone());
        Ok(entry)
    }

    pub(super) async fn lock_instance(
        &self,
        key: &InstanceKey,
        instance: &InstanceEntry,
        cancel: &CancelToken,
    ) -> Result<InstanceGuard> {
        let guard = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(BrowserError::Cancelled),
            guard = Arc::clone(&instance.last_used).lock_owned() => guard,
        };
        // A restart, cleanup or profile deletion can retire a queued request's instance.
        if self
            .read_table()
            .instances
            .get(key)
            .is_none_or(|current| !Arc::ptr_eq(&current.last_used, &instance.last_used))
        {
            return Err(BrowserError::NotFound(
                "The browser session ended. Open a new tab.".to_owned(),
            ));
        }
        Ok(InstanceGuard(guard))
    }

    pub(super) async fn lock_tab(
        &self,
        tab_id: &str,
        owner: Option<&str>,
        cancel: &CancelToken,
    ) -> Result<LockedTab> {
        let missing =
            || BrowserError::NotFound("The tab closed. List open tabs to continue.".to_owned());
        let (key, instance) = {
            let table = self.read_table();
            let tab = table.tabs.get(tab_id).ok_or_else(missing)?;
            if owner.is_some_and(|actor| tab.owner != actor) {
                return Err(BrowserError::Unauthorized(
                    "This tab belongs to another actor.".to_owned(),
                ));
            }
            let entry = table.instances.get(&tab.instance_key).ok_or_else(missing)?;
            (tab.instance_key.clone(), entry.clone())
        };
        let guard = self.lock_instance(&key, &instance, cancel).await?;
        // An earlier operation may have closed, navigated or paused this tab.
        let table = self.read_table();
        let tab = table
            .tabs
            .get(tab_id)
            .filter(|tab| {
                tab.instance_id == instance.instance_id
                    && owner.is_none_or(|actor| tab.owner == actor)
            })
            .ok_or_else(missing)?;
        Ok(LockedTab {
            tab: tab.clone(),
            _instance: guard,
        })
    }

    pub(super) async fn close_single_tab(
        &self,
        tab_id: &str,
        owner: Option<&str>,
        cancel: &CancelToken,
    ) -> Result<()> {
        let locked = self.lock_tab(tab_id, owner, cancel).await?;
        if owner.is_some() {
            locked.tab.require_active()?;
        }
        let key = &locked.tab.instance_key;
        if key.is_shared_pool() && self.count_tabs_for_instance(key) == 1 {
            // Clearing cookies requires a live tab and affects the entire instance.
            // If it fails, retire the anonymous pool before a queued caller can reuse it.
            match self.backend.clear_cookies(tab_id, cancel).await {
                Ok(()) => {}
                Err(BrowserError::Cancelled) => return Err(BrowserError::Cancelled),
                Err(_) => return self.forget_unavailable_tab(&locked.tab).await,
            }
        }
        match self.backend.close_tab(tab_id, cancel).await {
            Ok(()) | Err(BrowserError::NotFound(_)) => {}
            Err(error) => return Err(error),
        }
        remove_tab_from_table(&mut self.write_table(), tab_id);
        Ok(())
    }

    /// A closed tab cannot clear cookies. Retire its pool if no other owner is using it.
    pub(super) async fn forget_unavailable_tab(&self, tab: &OwnedTab) -> Result<()> {
        let retired = {
            let mut table = self.write_table();
            if table
                .tabs
                .get(&tab.tab_id)
                .is_none_or(|current| current.instance_id != tab.instance_id)
            {
                return Ok(());
            }
            remove_tab_from_table(&mut table, &tab.tab_id);
            if tab.instance_key.is_shared_pool()
                && !table.tabs.values().any(|t| t.instance_key.is_shared_pool())
            {
                table.instances.remove(&tab.instance_key)
            } else {
                None
            }
        };
        if let Some(instance) = retired {
            self.backend
                .stop_instance(&instance.instance_id, &CancelToken::new())
                .await?;
        }
        Ok(())
    }

    /// Close an actor's tabs, including popups created while waiting for an action to finish.
    pub async fn reap_actor(&self, actor_label: &str) -> Vec<String> {
        let cancel = CancelToken::new();
        let mut attempted = BTreeSet::new();
        let mut closed = Vec::new();
        loop {
            let next = self
                .read_table()
                .actors
                .get(actor_label)
                .and_then(|actor| actor.tab_order.iter().find(|id| !attempted.contains(*id)))
                .cloned();
            let Some(tab_id) = next else {
                break;
            };
            attempted.insert(tab_id.clone());
            if self.close_single_tab(&tab_id, None, &cancel).await.is_ok() {
                closed.push(tab_id);
            }
        }

        let key = InstanceKey::Isolated(actor_label.to_owned());
        let isolated = self.write_table().remove_instance(&key);
        if let Some(entry) = isolated
            && self
                .backend
                .stop_instance(&entry.instance_id, &cancel)
                .await
                .is_err()
        {
            warn!("Could not confirm shutdown of a closed actor's isolated browser");
        }
        closed
    }

    /// Hibernate idle instances without interrupting queued input or a human handoff.
    pub async fn sweep_idle(&self, now: Instant) -> IdleSweepReport {
        let cancel = CancelToken::new();
        let _start = self.instance_start_lock.lock().await;
        let retired = {
            let mut table = self.write_table();
            let mut idle = Vec::new();
            for (key, entry) in &table.instances {
                let Ok(last_used) = entry.last_used.try_lock() else {
                    continue;
                };
                let timeout = match key {
                    InstanceKey::EphemeralPool
                        if table.tabs.values().any(|tab| tab.instance_key == *key) =>
                    {
                        continue;
                    }
                    InstanceKey::EphemeralPool | InstanceKey::Isolated(_) => {
                        self.config.limits.pool_idle_secs
                    }
                    InstanceKey::Profile(_) => self.config.limits.profile_idle_secs,
                    InstanceKey::Attached => continue,
                };
                if timeout > 0
                    && now.saturating_duration_since(*last_used) >= Duration::from_secs(timeout)
                    && !table
                        .tabs
                        .values()
                        .any(|tab| tab.instance_key == *key && tab.status.is_paused())
                {
                    idle.push(key.clone());
                }
            }
            idle.into_iter()
                .filter_map(|key| {
                    table
                        .remove_instance(&key)
                        .map(|entry| (key, entry.instance_id))
                })
                .collect::<Vec<_>>()
        };
        let mut report = IdleSweepReport::default();
        for (key, instance_id) in retired {
            if self
                .backend
                .stop_instance(&instance_id, &cancel)
                .await
                .is_ok()
            {
                report.stopped_instances.push(format!("{key:?}"));
            } else {
                warn!("Could not confirm idle browser shutdown");
            }
        }
        report
    }
}
