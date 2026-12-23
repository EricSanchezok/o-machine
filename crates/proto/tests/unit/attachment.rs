// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use proto::attachment::AttachmentCategory;

#[test]
fn both_companions_classify_mime_by_essence_only() {
    use AttachmentCategory::{Document, Other, Photo};
    for (mime, category) in [
        ("Image/PNG; charset=utf-8", Photo),
        ("image/heic", Photo),
        ("text/markdown; charset=UTF-8", Document),
        ("application/pdf", Document),
        (
            "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
            Document,
        ),
        ("audio/wav", Other),
        ("video/mp4", Other),
        ("application/octet-stream", Other),
        ("image/*", Other),
        ("image", Other),
    ] {
        assert_eq!(AttachmentCategory::from_mime(mime), category);
        assert_eq!(
            serde_json::to_value(category).ok(),
            Some(serde_json::Value::from(category.as_str().to_owned()))
        );
    }
}
