// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Resolve resources through the active machine. Prepare and evaluate the
//! answer outside runtime locks, then commit only to the original pairing.

use super::HomieRuntime;
use crate::{AnswerRequest, AnswerView, HomieError, Result};
use om_ext_ui::contract::AnswerError;
use tokio::task::spawn_blocking;

impl From<AnswerError> for HomieError {
    fn from(error: AnswerError) -> Self {
        match error {
            AnswerError::Download(source) => Self::from(source),
            other => Self::InvalidArgument(other.to_string()),
        }
    }
}

impl HomieRuntime {
    /// Open or update one message's interactive view without sending a message.
    pub async fn interactive_answer(
        &self,
        generation: &str,
        request: AnswerRequest,
    ) -> Result<AnswerView> {
        let session = self.control_session(Some(generation))?;
        let occurrence = request.occurrence()?;
        let key = occurrence.clone();
        let store = self.shared.store.clone();
        let scope = session.choice_scope.clone();
        let choices = async move {
            spawn_blocking(move || store.answer_choices(&scope, &key))
                .await
                .map_err(|_| HomieError::NotConnected)?
        };
        let transition = session
            .cancel
            .run_until_cancelled(async {
                let prepared = session
                    .answers
                    .load(&session.client, request.document_id.clone())
                    .await?;
                session.answers.transition(prepared, request, choices).await
            })
            .await
            .ok_or(HomieError::NotConnected)??;
        let shared = self.shared.clone();
        let view = spawn_blocking(move || {
            // Move the whole transition, including its permit, to this worker.
            let transition = transition;
            if !shared.is_current_session(session.generation) || session.cancel.is_cancelled() {
                return Err(HomieError::NotConnected);
            }
            if let Some(bytes) = &transition.saved {
                shared
                    .store
                    .save_answer_choices(&session.choice_scope, &occurrence, bytes)?;
            }
            Ok(transition.view)
        })
        .await
        .map_err(|_| HomieError::NotConnected)??;
        self.control_session(Some(generation))?;
        Ok(view)
    }
}
