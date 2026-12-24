// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Only first use requires Control. Once prepared, a view remains interactive
//! through a connection loss, but never across a pairing or credential change.

use super::{
    AnswerRequest, AnswerView, RuntimeError, RuntimeResult, SessionHandle, control::RequestClass,
    session::Session,
};
use crate::{RoamieError, contract::lifecycle::ApplicationState};
use om_ext_ui::contract::AnswerError;
use std::sync::Arc;

impl From<AnswerError> for RuntimeError {
    fn from(error: AnswerError) -> Self {
        match error {
            AnswerError::Stale => RoamieError::InvalidTransition.into(),
            AnswerError::Download(source) => Self::from(source),
            AnswerError::Unavailable => Self::Interrupted,
            AnswerError::Invalid(_) | AnswerError::Computation => Self::Protocol,
        }
    }
}

fn require_visible_session(session: &Session) -> RuntimeResult<()> {
    let environment = session.stored.chat()?.environment();
    environment.require_authenticated()?;
    if !environment.planes.control {
        return Err(RuntimeError::PermissionDenied);
    }
    if environment.application == ApplicationState::Background {
        return Err(RuntimeError::Interrupted);
    }
    Ok(())
}

impl SessionHandle {
    pub async fn interactive_answer(&self, request: AnswerRequest) -> RuntimeResult<AnswerView> {
        let occurrence = request.occurrence()?;
        let answers = self
            .call(|session, _| {
                require_visible_session(session)?;
                Ok(Arc::clone(&session.answers))
            })
            .await?;
        let id = request.document_id.clone();
        let prepared = if let Some(cached) = answers.cached(&id) {
            cached
        } else {
            let answers = &answers;
            // Visibility can enqueue several cards at once. Wait off the
            // session worker, within the current transport's cancellation scope.
            self.control_with_admission(
                |_, link, _| Ok(Arc::clone(link.requests.pool(RequestClass::Download))),
                |client, pool| {
                    let reservation = Arc::clone(pool).acquire_owned();
                    async move {
                        let _permit = reservation.await.map_err(|_| RuntimeError::Interrupted)?;
                        Ok(answers.load(&client, id).await?)
                    }
                },
            )
            .await?
        };

        let key = occurrence.clone();
        let choices = self.call(move |session, resources| {
            require_visible_session(session)?;
            Ok(resources.store.answer_choices(&session.pairing, &key)?)
        });
        let transition = answers.transition(prepared, request, choices).await?;
        self.call(move |session, resources| {
            require_visible_session(session)?;
            if let Some(bytes) = &transition.saved {
                resources
                    .store
                    .save_answer_choices(&session.pairing, &occurrence, bytes)?;
            }
            Ok(transition.view)
        })
        .await
    }
}
