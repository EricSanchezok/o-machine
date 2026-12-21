// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

#[path = "../../src/runtime_handle/presentation/uploads.rs"]
mod presentation;

use o_machine_roamie_core::{
    contract::identifiers::{LocalAttachmentId, LocalMessageId},
    runtime::{RuntimeError, UploadFailure, UploadId, UploadProgress},
};
use o_machine_roamie_ffi::{Failure, FailureCode};
use serde_json::json;

#[test]
fn a_late_failure_replaces_only_the_matching_message_and_attachment()
-> Result<(), Box<dyn std::error::Error>> {
    let id = UploadId {
        message: LocalMessageId::new(1)?,
        attachment: LocalAttachmentId::new(9)?,
    };
    let other_file = UploadId {
        attachment: LocalAttachmentId::new(10)?,
        ..id
    };
    let other_message = UploadId {
        message: LocalMessageId::new(2)?,
        ..id
    };
    let progress = [other_message, id, other_file].map(|id| UploadProgress {
        id,
        attempt: 2,
        bytes_streamed: 8,
        total_bytes: 24,
    });
    let failure = UploadFailure {
        id,
        error: RuntimeError::PermissionDenied,
    };
    let rows = presentation::upload_rows(&progress, vec![failure]);
    assert_eq!(
        serde_json::to_value(rows)?,
        json!([
            {"message":"1","attachment":"9","bytes":0,"total":0,"error":"permission_denied"},
            {"message":"1","attachment":"10","bytes":8,"total":24,"error":null},
            {"message":"2","attachment":"9","bytes":8,"total":24,"error":null}
        ])
    );
    Ok(())
}
