// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Library queries use committed local history even when the transport is offline.

use super::{RuntimeResult, SessionHandle};
use crate::contract::attachments::{AttachmentPage, AttachmentQuery};

impl SessionHandle {
    /// Each worker command commits at most one batch. Re-entering the queue
    /// lets live events run and checks the session again after a switch.
    pub async fn attachments(
        &self,
        mut query: AttachmentQuery,
        limit: usize,
    ) -> RuntimeResult<AttachmentPage> {
        loop {
            let (request, page) = self
                .call(move |session, resources| {
                    session
                        .stored
                        .chat()?
                        .environment()
                        .require_authenticated()?;
                    let page = resources.store.index_and_read_attachments(
                        &session.pairing,
                        &query,
                        limit,
                    )?;
                    Ok((query, page))
                })
                .await?;
            if let Some(page) = page {
                return Ok(page);
            }
            query = request;
        }
    }
}
