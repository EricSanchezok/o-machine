// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Canonical lowercase hex SHA-256 and `BlobId` formatting tests.

use storage::{BLOB_ID_PREFIX, content_blob_id, sha256_bytes, sha256_hex};

#[test]
fn sha256_hex_and_content_blob_id_format_canonical_lowercase_digests() {
    let expected = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
    assert_eq!(sha256_hex(b"abc"), expected);
    let raw = sha256_bytes(b"abc");
    assert_eq!(raw[0], 0xba);
    assert_eq!(raw[31], 0xad);

    let id = content_blob_id(b"abc");
    assert_eq!(id.as_str(), format!("{BLOB_ID_PREFIX}{expected}"));
    assert_ne!(id, content_blob_id(b"abd"));
}
