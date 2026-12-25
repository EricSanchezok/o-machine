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

#[test]
fn both_mobile_importers_get_upload_eligibility_from_the_detected_header() {
    use o_machine_roamie_ffi::extension_entry::detect_image_type;
    for (prefix, mime, eligible) in [
        (b"\xff\xd8\xff".as_slice(), "image/jpeg", true),
        (b"\x89PNG\r\n\x1a\n", "image/png", true),
        (b"RIFF\x0c\x00\x00\x00WEBPVP8 ", "image/webp", true),
        (b"GIF89a", "image/gif", false),
        (
            b"\x00\x00\x00\x18ftypheic\x00\x00\x00\x00",
            "image/heic",
            false,
        ),
    ] {
        let detected = detect_image_type(prefix.to_vec());
        assert_eq!(detected.as_ref().map(|file| file.mime.as_str()), Some(mime));
        assert_eq!(
            detected.map(|file| file.can_optimize_upload),
            Some(eligible)
        );
    }
    assert!(detect_image_type(b"%PDF".to_vec()).is_none());
}
