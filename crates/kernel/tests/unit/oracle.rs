// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `ModelSpec::supports_mime` pattern matching tests.

use kernel::oracle::ModelSpec;

#[test]
fn model_spec_matches_wildcards_parameters_and_case_insensitively() {
    let spec = ModelSpec {
        id: "claude-sonnet-4-5".to_owned(),
        vendor: "anthropic".to_owned(),
        supported_mimes: vec!["image/*".to_owned(), "application/pdf".to_owned()],
        max_context_tokens: 200_000,
        max_output_tokens: 16_384,
        supports_reasoning: Some(true),
    };

    assert!(spec.supports_mime("image/png"));
    assert!(spec.supports_mime("IMAGE/JPEG; quality=90"));
    assert!(spec.supports_mime("application/pdf; version=1.7"));
    assert!(!spec.supports_mime("audio/mpeg"));
    assert!(!spec.supports_mime("image/"));
    assert!(!spec.supports_mime("/png"));
    assert!(!spec.supports_mime("malformed"));

    let omni = ModelSpec {
        supported_mimes: vec!["*/*".to_owned()],
        ..spec
    };
    assert!(omni.supports_mime("video/mp4"));
    assert!(!omni.supports_mime("not-a-mime"));
}
