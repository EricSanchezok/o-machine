// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Expose typed mobile projections only. Keep SDK handles and raw control responses private.

use super::{RuntimeError, RuntimeResult, SessionHandle, transport::Transport, worker::Resources};
use crate::{
    RoamieError,
    contract::{
        cancellation::CancellationScope, extension::ServerCapabilities, identifiers::TurnId,
        oracle::ModelChoices, telemetry::ContextOccupancy,
    },
};
use sdk::OMachineClient;
use std::sync::Arc;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

#[derive(Clone, Copy)]
pub(super) enum RequestClass {
    Interactive,
    Cancellation,
    Download,
    Location,
}

/// Per connection. A slow range consumer or a burst of history reads must
/// leave a route for stopping a Bot and cancelling a Foreground turn.
pub(super) struct RequestLimits {
    interactive: Arc<Semaphore>,
    cancellation: Arc<Semaphore>,
    downloads: Arc<Semaphore>,
    location: Arc<Semaphore>,
}

impl RequestLimits {
    pub(super) fn new() -> Self {
        Self {
            interactive: Arc::new(Semaphore::new(4)),
            cancellation: Arc::new(Semaphore::new(2)),
            downloads: Arc::new(Semaphore::new(4)),
            // One long poll per phone must leave the interactive pool intact.
            location: Arc::new(Semaphore::new(1)),
        }
    }

    pub(super) fn pool(&self, class: RequestClass) -> &Arc<Semaphore> {
        match class {
            RequestClass::Interactive => &self.interactive,
            RequestClass::Cancellation => &self.cancellation,
            RequestClass::Download => &self.downloads,
            RequestClass::Location => &self.location,
        }
    }

    pub(super) fn reserve(&self, class: RequestClass) -> RuntimeResult<OwnedSemaphorePermit> {
        Arc::clone(self.pool(class))
            .try_acquire_owned()
            .map_err(|_| RuntimeError::AtCapacity)
    }
}

impl SessionHandle {
    pub(super) async fn control<T: Send, F: Future<Output = RuntimeResult<T>> + Send>(
        &self,
        operation: impl FnOnce(Arc<OMachineClient>) -> F,
    ) -> RuntimeResult<T> {
        self.control_for(RequestClass::Interactive, operation).await
    }

    pub(super) async fn control_for<T: Send, F: Future<Output = RuntimeResult<T>> + Send>(
        &self,
        class: RequestClass,
        operation: impl FnOnce(Arc<OMachineClient>) -> F,
    ) -> RuntimeResult<T> {
        self.control_with_admission(
            move |_, link, _| link.requests.reserve(class),
            |client, _| operation(client),
        )
        .await
    }

    /// Admission is serialized with the session check and staged upload scheduler.
    /// Hold the reservation across cancellation, I/O and the generation check.
    pub(super) async fn control_with_admission<
        Permit: Send + 'static,
        T: Send,
        F: Future<Output = RuntimeResult<T>> + Send,
    >(
        &self,
        reserve: impl FnOnce(&crate::ChatSession, &Transport, &Resources) -> RuntimeResult<Permit>
        + Send
        + 'static,
        operation: impl FnOnce(Arc<OMachineClient>, &Permit) -> F,
    ) -> RuntimeResult<T> {
        let (client, cancelled, permit) = self
            .call(move |session, resources| {
                let chat = session.stored.chat()?;
                let environment = chat.environment();
                environment.require_delivery_connection()?;
                if !environment.planes.control {
                    return Err(RuntimeError::PermissionDenied);
                }
                let link = session
                    .transport
                    .as_ref()
                    .ok_or(RuntimeError::Interrupted)?;
                let permit = reserve(chat, link, resources)?;
                Ok((Arc::clone(&link.client), link.cancelled.clone(), permit))
            })
            .await?;
        let result = tokio::select! {
            biased;
            () = cancelled.cancelled() => return Err(RoamieError::StaleSession.into()),
            value = operation(client, &permit) => value,
        };
        let expected = self.id.clone();
        let failure = result
            .as_ref()
            .err()
            .copied()
            .filter(|error| error.ends_authentication());
        // The generation may change after the RPC wins the cancellation race.
        // Commit a terminal failure before releasing the result to the host.
        self.runtime
            .call(move |worker| {
                worker.with_session(&expected, |session, _| {
                    session
                        .stored
                        .chat()?
                        .environment()
                        .require_delivery_connection()
                        .map_err(RuntimeError::from)
                })?;
                if let Some(error) = failure {
                    worker.fail(error);
                }
                Ok(())
            })
            .await?;
        result
    }

    pub async fn discover_services(&self) -> RuntimeResult<ServerCapabilities> {
        self.control(|client| async move {
            Ok(ServerCapabilities::from_control_catalog(
                &client.runtime().controls().await?,
            ))
        })
        .await
    }

    pub async fn model_choices(&self) -> RuntimeResult<ModelChoices> {
        self.control(
            |client| async move { Ok(ModelChoices::from(&client.runtime().models().await?)) },
        )
        .await
    }

    pub async fn context_occupancy(&self) -> RuntimeResult<ContextOccupancy> {
        self.control(|client| async move {
            Ok(ContextOccupancy::from(
                &client.timeline().context("foreground", false).await?,
            ))
        })
        .await
    }

    /// A successful RPC acknowledges the targeted request. The Data stream owns turn completion.
    pub async fn cancel_turn(&self, turn_id: TurnId) -> RuntimeResult<()> {
        let channel = self.id.channel.clone();
        self.control_with_admission(
            move |chat, link, _| {
                let plan = chat.prepare_cancellation(
                    CancellationScope::Trajectory { turn_id },
                    &chat.version().session_id,
                )?;
                if plan.turn_ids != [turn_id] {
                    return Err(RoamieError::CancellationUnavailable.into());
                }
                link.requests.reserve(RequestClass::Cancellation)
            },
            move |client, _| async move {
                let source = client.timeline().cancel(None, Some(turn_id.get())).await?;
                if source != channel.source_id {
                    return Err(RoamieError::ChannelMismatch.into());
                }
                Ok(())
            },
        )
        .await
    }
}
