// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Reconcile the status snapshot with failures observed on a later worker tick.

use super::{Failure, FailureCode};
use o_machine_roamie_core::runtime::{UploadFailure, UploadProgress};
use serde::Serialize;
use std::collections::BTreeMap;

#[derive(Serialize)]
pub(super) struct Upload {
    message: String,
    attachment: String,
    bytes: u64,
    total: u64,
    error: Option<FailureCode>,
}

impl From<&UploadProgress> for Upload {
    fn from(value: &UploadProgress) -> Self {
        Self {
            message: value.id.message.into(),
            attachment: value.id.attachment.into(),
            bytes: value.bytes_streamed,
            total: value.total_bytes,
            error: None,
        }
    }
}

pub(super) fn upload_rows(
    progress: &[UploadProgress],
    failures: Vec<UploadFailure>,
) -> Vec<Upload> {
    // Attachment IDs are only unique within a message. A newer failure
    // replaces its in-flight row while retaining other messages' progress.
    let mut rows: BTreeMap<_, _> = progress
        .iter()
        .map(|item| (item.id, Upload::from(item)))
        .collect();
    for failure in failures {
        rows.insert(
            failure.id,
            Upload {
                message: failure.id.message.into(),
                attachment: failure.id.attachment.into(),
                bytes: 0,
                total: 0,
                error: Some(Failure::from(failure.error).code),
            },
        );
    }
    rows.into_values().collect()
}
