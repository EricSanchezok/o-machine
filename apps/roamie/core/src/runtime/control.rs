// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Expose typed mobile projections only. Keep SDK handles and raw control responses private.

use super::{RuntimeError, RuntimeResult, SessionHandle};
use crate::{
    RoamieError,
    contract::{
        cancellation::CancellationScope, extension::ServerCapabilities, identifiers::TurnId,
        oracle::ModelChoices, telemetry::ContextOccupancy,
    },
};
use sdk::OMachineClient;
use std::sync::Arc;

impl SessionHandle {
    pub(super) async fn control<T: Send, F: Future<Output = RuntimeResult<T>> + Send>(
        &self,
        operation: impl FnOnce(Arc<OMachineClient>) -> F,
    ) -> RuntimeResult<T> {
        self.control_after(|_| Ok(()), operation).await
    }

    async fn control_after<T: Send, F: Future<Output = RuntimeResult<T>> + Send>(
        &self,
        validate: impl FnOnce(&crate::ChatSession) -> RuntimeResult<()> + Send + 'static,
        operation: impl FnOnce(Arc<OMachineClient>) -> F,
    ) -> RuntimeResult<T> {
        let (client, cancelled, _slot) = self
            .call(move |session, _| {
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
                let permit = Arc::clone(&link.control_slots)
                    .try_acquire_owned()
                    .map_err(|_| RuntimeError::AtCapacity)?;
                validate(chat)?;
                Ok((Arc::clone(&link.client), link.cancelled.clone(), permit))
            })
            .await?;
        let result = tokio::select! {
            biased;
            () = cancelled.cancelled() => return Err(RoamieError::StaleSession.into()),
            value = operation(client) => value,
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
        self.control_after(
            move |chat| {
                let plan = chat.prepare_cancellation(
                    CancellationScope::Trajectory { turn_id },
                    &chat.version().session_id,
                )?;
                if plan.turn_ids != [turn_id] {
                    return Err(RoamieError::CancellationUnavailable.into());
                }
                Ok(())
            },
            move |client| async move {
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
