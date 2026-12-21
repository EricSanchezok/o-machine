// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use proto::pairing::{PAIRING_TICKET_VERSION, PairingTicket};
use proto::{
    ConnectionTransport, EndpointTransport, IrohEndpointUri, IrohRelayMode, MachineId,
    TransportUriError, classify_endpoint_transport, is_iroh_endpoint, validate_iroh_relay_url,
};

use crate::TestResult;

const SAMPLE_ID: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

#[test]
fn iroh_endpoint_uri_parses_canonicalizes_and_deduplicates_relays() -> TestResult {
    let upper_id = SAMPLE_ID.to_ascii_uppercase();
    let bare = IrohEndpointUri::parse(&format!("IROH://{upper_id}/"))?;
    assert_eq!(bare.endpoint_id, SAMPLE_ID);
    assert!(bare.relay_urls.is_empty());
    assert_eq!(bare.to_canonical_string(), format!("iroh://{SAMPLE_ID}"));

    let with_relays = IrohEndpointUri::parse(&format!(
        "iroh://{upper_id}?relay=https%3A%2F%2Frelay-hk.example.com%2F&relay=https://relay-sg.example.com&relay=https://relay-hk.example.com"
    ))?;
    assert_eq!(
        with_relays.relay_urls,
        vec![
            "https://relay-hk.example.com".to_owned(),
            "https://relay-sg.example.com".to_owned(),
        ]
    );
    let canonical = with_relays.to_canonical_string();
    assert_eq!(
        canonical,
        format!(
            "iroh://{SAMPLE_ID}?relay=https://relay-hk.example.com&relay=https://relay-sg.example.com"
        )
    );
    assert_eq!(IrohEndpointUri::parse(&canonical)?, with_relays);

    let loopback =
        IrohEndpointUri::parse(&format!("iroh://{SAMPLE_ID}?relay=http://127.0.0.1:3340/"))?;
    assert_eq!(
        loopback.relay_urls,
        vec!["http://127.0.0.1:3340".to_owned()]
    );
    Ok(())
}

#[test]
fn iroh_endpoint_uri_rejects_malformed_ids_paths_unknown_params_and_insecure_relays() {
    let cases = [
        "https://example.com",
        "iroh://not-hex",
        "iroh://0123456789abcdef",
        &format!("iroh://{SAMPLE_ID}/extra/path"),
        &format!("iroh://user@{SAMPLE_ID}"),
        &format!("iroh://{SAMPLE_ID}:443"),
        &format!("iroh://{SAMPLE_ID}#frag"),
        &format!("iroh://{SAMPLE_ID}?"),
        &format!("iroh://{SAMPLE_ID}?foo=bar"),
        &format!("iroh://{SAMPLE_ID}?relay=https://relay.example.com/path"),
        &format!("iroh://{SAMPLE_ID}?relay=https://relay.example.com%2Fpath"),
        &format!("iroh://{SAMPLE_ID}?relay=http://relay.example.com"),
        &format!("iroh://{SAMPLE_ID}?relay=https://relay.example.com?x=1"),
        &format!(
            "iroh://{SAMPLE_ID}?relay=https://r1.a&relay=https://r2.a&relay=https://r3.a&relay=https://r4.a&relay=https://r5.a"
        ),
    ];
    for raw in cases {
        assert!(
            IrohEndpointUri::parse(raw).is_err(),
            "expected error for invalid iroh URI '{raw}'"
        );
    }
    assert!(matches!(
        validate_iroh_relay_url("http://8.8.8.8:3340"),
        Err(TransportUriError::InvalidRelayUrl(_))
    ));
}

#[test]
fn transport_classification_and_relay_mode_parse_cleanly() -> TestResult {
    assert!(is_iroh_endpoint(&format!("iroh://{SAMPLE_ID}")));
    assert!(is_iroh_endpoint(&format!("  IROH://{SAMPLE_ID}")));
    assert!(!is_iroh_endpoint("https://example.com"));

    assert_eq!(
        classify_endpoint_transport("https://emily.example.com"),
        Some(EndpointTransport::DirectHttps)
    );
    assert_eq!(
        classify_endpoint_transport("http://127.0.0.1:8080"),
        Some(EndpointTransport::DirectHttp)
    );
    assert_eq!(
        classify_endpoint_transport(&format!("iroh://{SAMPLE_ID}")),
        Some(EndpointTransport::Iroh)
    );
    assert_eq!(classify_endpoint_transport("ftp://example.com"), None);

    assert_eq!("default".parse::<IrohRelayMode>()?, IrohRelayMode::Default);
    assert_eq!("custom".parse::<IrohRelayMode>()?, IrohRelayMode::Custom);
    assert_eq!(
        "disabled".parse::<IrohRelayMode>()?,
        IrohRelayMode::Disabled
    );
    assert!("bogus".parse::<IrohRelayMode>().is_err());

    assert_eq!(ConnectionTransport::DirectHttps.as_str(), "direct_https");
    assert_eq!(ConnectionTransport::DirectHttp.as_str(), "direct_http");
    assert_eq!(ConnectionTransport::IrohDirect.as_str(), "iroh_direct");
    assert_eq!(ConnectionTransport::IrohRelayed.as_str(), "iroh_relayed");
    Ok(())
}

#[test]
fn pairing_ticket_v1_round_trips_mixed_https_and_iroh_endpoints() -> TestResult {
    let iroh_ep = format!("iroh://{SAMPLE_ID}?relay=https://relay-hk.example.com");
    let ticket = PairingTicket {
        version: PAIRING_TICKET_VERSION,
        machine_id: MachineId::from_sha256_bytes(&[0x42; 32]),
        endpoints: vec!["https://emily.example.com".to_owned(), iroh_ep.clone()],
        code: "om_pair_1234567890abcdef".to_owned(),
        expires_at: 1_800_000_000_000,
    };
    let uri = ticket.to_uri()?;
    let decoded = PairingTicket::from_uri(&uri)?;
    assert_eq!(decoded, ticket);
    assert_eq!(decoded.endpoints[1], iroh_ep);
    Ok(())
}
