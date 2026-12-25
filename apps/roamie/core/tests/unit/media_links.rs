// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use super::fixtures::TestResult;
use o_machine_roamie_core::runtime::{MediaLink, RuntimeError};
use proto::{
    BlobId,
    control::{BlobDisposition, BlobPresignReceipt},
};

#[test]
fn iroh_endpoints_are_rejected_for_direct_media_links() -> TestResult {
    let blob =
        BlobId::new("sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef")?;
    let ticket = "valid_ticket.123-abc";
    let url_path = format!("/v1/blobs/{blob}?ticket={ticket}");
    let receipt = BlobPresignReceipt {
        id: blob.clone(),
        url_path: url_path.clone(),
        ticket: ticket.to_owned(),
        expires_at_ms: 1_800_000_000_000,
        disposition: BlobDisposition::Inline,
    };
    for rejected in [
        "iroh://0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
        "iroh://0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef?relay=https%3A%2F%2Frelay.example.com",
        "IROH://0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
        "http://192.0.2.10:8080",
        "wss://machine.example.com",
    ] {
        assert_eq!(
            MediaLink::resolve_ticket_url(rejected, &receipt, &blob, BlobDisposition::Inline),
            Err(RuntimeError::Protocol)
        );
    }
    for (accepted, origin) in [
        ("https://machine.example.com", "https://machine.example.com"),
        (
            "https://machine.example.com/",
            "https://machine.example.com",
        ),
        ("http://127.0.0.1:8080", "http://127.0.0.1:8080"),
    ] {
        let resolved =
            MediaLink::resolve_ticket_url(accepted, &receipt, &blob, BlobDisposition::Inline)?;
        assert_eq!(resolved, format!("{origin}{url_path}"));
        assert!(!resolved.starts_with("iroh://"));
    }
    Ok(())
}
