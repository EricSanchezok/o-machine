// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Golden FIPS 180-4 SHA-256 test vectors and canonical `BlobId` formatting tests.

use storage::{BLOB_ID_PREFIX, content_blob_id, sha256_bytes, sha256_hex};

#[test]
fn sha256_matches_nist_fips_180_4_standard_vectors() {
    // Empty input.
    assert_eq!(
        sha256_hex(b""),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    // Single-block short vector ("abc").
    assert_eq!(
        sha256_hex(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    // Exact 55-byte single-block padding boundary.
    assert_eq!(
        sha256_hex(&[b'a'; 55]),
        "9f4390f8d30c2dd92ec9f095b65e2b9ae9b0a925a5258e241c9f1e910f734318"
    );
    // Exact 56-byte boundary forcing spill into a second 64-byte padding block.
    assert_eq!(
        sha256_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
        "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
    );
    // Exact 64-byte single-block payload boundary.
    assert_eq!(
        sha256_hex(&[b'a'; 64]),
        "ffe054fe7ae0cb6dc65c3af9b61d5209f439851db43d0ba5997337df154668eb"
    );
    // Official NIST 112-byte multi-block vector.
    assert_eq!(
        sha256_hex(
            b"abcdefghbcdefghicdefghijdefghijkefghijklfghijklmghijklmnhijklmnoijklmnopjklmnopqklmnopqrlmnopqrsmnopqrstnopqrstu"
        ),
        "cf5b16a778af8380036ce59e7b0492370b249b11e8f07a51afac45037afee9d1"
    );
    // Raw bytes match hex encoding.
    let raw = sha256_bytes(b"abc");
    assert_eq!(raw[0], 0xba);
    assert_eq!(raw[31], 0xad);
}

#[test]
fn content_blob_id_uses_canonical_sha256_prefix_and_is_deterministic() {
    let id1 = content_blob_id(b"o-machine multimodal payload");
    let id2 = content_blob_id(b"o-machine multimodal payload");
    let other = content_blob_id(b"o-machine multimodal payload!");

    assert_eq!(id1, id2);
    assert_ne!(id1, other);
    assert!(id1.as_str().starts_with(BLOB_ID_PREFIX));
    assert_eq!(id1.as_str().len(), BLOB_ID_PREFIX.len() + 64);
}
