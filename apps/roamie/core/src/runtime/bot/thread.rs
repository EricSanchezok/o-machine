// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The session worker selects one Bot at a time. A fresh child token fences even
//! a rapid switch away and back to the same Bot within a single session.

use super::{Observation, RuntimeError, RuntimeResult, SessionHandle, stream};
use crate::{
    BotTimeline, RoamieError,
    contract::{bot::BotActivity, connection::ConnectionState},
    runtime::control::RequestClass,
    storage::StorageError,
};
use proto::BotId;
use sdk::{CancelToken, OMachineClient};
use std::{collections::VecDeque, sync::Arc};
use tokio::sync::watch;

const RECENT_THREADS: usize = 3;

#[derive(Debug, Clone)]
pub struct BotThreadSnapshot {
    pub connection: ConnectionState,
    pub error: Option<RuntimeError>,
    /// May be a previous committed window during connection setup or recovery.
    pub timeline: Option<BotTimeline>,
    pub activity: Option<BotActivity>,
}

#[derive(Default)]
pub(in crate::runtime) struct BotThreads {
    active: Option<(CancelToken, watch::Receiver<BotThreadSnapshot>)>,
    recent: VecDeque<BotTimeline>,
}

impl BotThreads {
    fn retire(&mut self) {
        if let Some((cancelled, state)) = self.active.take() {
            cancelled.cancel();
            if let Some(mut timeline) = state.borrow().timeline.clone() {
                timeline.clear_preview();
                self.recent.push_front(timeline);
                self.recent.truncate(RECENT_THREADS);
            }
        }
    }

    pub(in crate::runtime) fn release_cancelled(&mut self) {
        if self
            .active
            .as_ref()
            .is_some_and(|(cancelled, _)| cancelled.is_cancelled())
        {
            self.retire();
        }
    }

    fn take_recent(&mut self, id: &BotId) -> Option<BotTimeline> {
        let index = self.recent.iter().position(|entry| entry.bot_id() == id)?;
        self.recent.remove(index)
    }
}

/// Each clone has its own notification cursor. Releasing the last handle
/// closes the subscription without stopping remote work.
#[derive(Clone)]
pub struct BotThread {
    pub(super) session: SessionHandle,
    pub(super) bot_id: BotId,
    _lifetime: Arc<proto::CancelGuard>,
    cancelled: CancelToken,
    updates: watch::Receiver<BotThreadSnapshot>,
}

impl SessionHandle {
    pub async fn open_bot(&self, bot_id: BotId) -> RuntimeResult<BotThread> {
        // The gateway accepts aliases for commands, but Signal filters use exact IDs.
        if bot_id.starts_with("bot:") || bot_id.trim() != bot_id.as_str() {
            return Err(RoamieError::InvalidIdentifier.into());
        }
        let owner = self.clone();
        self.call(move |session, resources| {
            let environment = session.stored.chat()?.environment();
            environment.require_delivery_connection()?;
            if !environment.planes.control {
                return Err(RuntimeError::PermissionDenied);
            }
            let link = session
                .transport
                .as_mut()
                .ok_or(RuntimeError::Interrupted)?;
            session.bot_threads.retire();
            let initial = BotThreadSnapshot {
                connection: ConnectionState::Connecting,
                error: None,
                timeline: session.bot_threads.take_recent(&bot_id),
                activity: None,
            };
            let (sender, updates) = watch::channel(initial);
            let cancelled = link.cancelled.child();
            session.bot_threads.active = Some((cancelled.clone(), updates.clone()));
            let subscription = stream::Subscription {
                owner: session.id.clone(),
                bot_id: bot_id.clone(),
                client: Arc::clone(&link.client),
                history_window: resources.config.history_window,
                reconnect: resources.config.reconnect.clone(),
                updates: sender,
            };
            let lifetime = cancelled.clone();
            link.spawn(async move {
                tokio::select! {
                    biased;
                    () = lifetime.cancelled() => Observation::BotThreadEnded,
                    error = subscription.run() => {
                        if error.ends_authentication() {
                            Observation::Disconnected(error)
                        } else {
                            Observation::BotThreadEnded
                        }
                    },
                }
            });
            Ok(BotThread {
                session: owner,
                bot_id,
                _lifetime: Arc::new(cancelled.drop_guard()),
                cancelled,
                updates,
            })
        })
        .await
    }
}

impl BotThread {
    pub const fn bot_id(&self) -> &BotId {
        &self.bot_id
    }

    pub(super) fn require_focus(&self) -> RuntimeResult<()> {
        if self.cancelled.is_cancelled() {
            return Err(RoamieError::StaleOperation.into());
        }
        Ok(())
    }

    pub async fn snapshot(&mut self) -> RuntimeResult<BotThreadSnapshot> {
        self.require_focus()?;
        self.session
            .call(|session, _| {
                session
                    .stored
                    .chat()?
                    .environment()
                    .require_authenticated()?;
                Ok(())
            })
            .await?;
        self.require_focus()?;
        Ok(self.updates.borrow_and_update().clone())
    }

    pub async fn changed(&mut self) -> RuntimeResult<BotThreadSnapshot> {
        tokio::select! {
            biased;
            () = self.cancelled.cancelled() => return Err(RoamieError::StaleOperation.into()),
            result = self.updates.changed() => result.map_err(|_| RuntimeError::Closed)?,
        }
        self.snapshot().await
    }

    pub(super) async fn while_focused<T>(
        &self,
        operation: impl Future<Output = RuntimeResult<T>> + Send,
    ) -> RuntimeResult<T> {
        tokio::select! {
            biased;
            () = self.cancelled.cancelled() => Err(RoamieError::StaleOperation.into()),
            result = operation => result,
        }
    }

    pub(super) async fn control<T: Send, F: Future<Output = RuntimeResult<T>> + Send>(
        &self,
        class: RequestClass,
        operation: impl FnOnce(Arc<OMachineClient>) -> F + Send,
    ) -> RuntimeResult<T> {
        self.require_focus()?;
        let result = self
            .session
            .control_for(class, |client| self.while_focused(operation(client)))
            .await?;
        self.require_focus()?;
        Ok(result)
    }

    /// Extend a held snapshot backwards without racing or replacing the live window.
    pub async fn load_earlier(
        &self,
        timeline: &mut BotTimeline,
        limit: usize,
    ) -> RuntimeResult<bool> {
        self.require_focus()?;
        if timeline.bot_id() != &self.bot_id || timeline.session_id() != self.session.id() {
            return Err(RoamieError::StaleOperation.into());
        }
        if !(1..=1000).contains(&limit) {
            return Err(StorageError::InvalidWindow.into());
        }
        let Some(before) = timeline.next_before() else {
            return Ok(false);
        };
        let stream = format!("bot:{}", self.bot_id);
        let page = self
            .control(RequestClass::Interactive, move |client| async move {
                Ok(client
                    .timeline()
                    .events_before(&stream, Some(before.get()), Some(limit))
                    .await?)
            })
            .await?;
        let loaded = !page.events.is_empty();
        timeline.prepend_history(before, page, limit)?;
        Ok(loaded)
    }
}
