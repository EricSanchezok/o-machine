// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Unit tests for [`WireCodec`], [`JsonCodec`], [`GzipJsonCodec`], and custom codec extensibility.

use bytes::Bytes;
use gateway::codec::{
    CodecKind, GzipJsonCodec, JsonCodec, WireCodec, WirePayload, decode_with, encode_with,
};
use gateway::error::{GatewayError, Result};
use proto::SourceId;
use proto::event::{Part, Priority, Source};
use proto::wire::DataClientFrame;

use crate::TestResult;

#[test]
fn json_codec_round_trip_and_frame_size_cap() -> TestResult {
    let frame = DataClientFrame::Send {
        idempotency_key: "idem-json-1".to_owned(),
        parts: vec![Part::text("hello world")],
        source: Source::new(SourceId::new("cli:dev")?, "cli"),
        priority: Priority::High,
    };

    let wire = CodecKind::Json.encode_frame(&frame, 4096)?;
    assert!(matches!(wire, WirePayload::Text(_)));
    let decoded: DataClientFrame = CodecKind::Json.decode_frame(&wire, 4096)?;
    assert_eq!(decoded, frame);

    let Err(err) = CodecKind::Json.encode_frame(&frame, 16) else {
        return Err("frame exceeding cap must fail".into());
    };
    assert!(matches!(err, GatewayError::FrameTooLarge { max_bytes: 16 }));

    let Err(dec_err) = CodecKind::Json.decode_frame::<DataClientFrame>(&wire, 16) else {
        return Err("oversize decode must fail".into());
    };
    assert!(matches!(
        dec_err,
        GatewayError::FrameTooLarge { max_bytes: 16 }
    ));
    Ok(())
}

#[test]
fn gzip_codec_compresses_100kib_payload_and_round_trips() -> TestResult {
    let repeated = "O-Machine gateway wire compression benchmark payload! ".repeat(2048);
    assert!(repeated.len() > 100 * 1024);

    let frame = DataClientFrame::Send {
        idempotency_key: "idem-gzip-100k".to_owned(),
        parts: vec![Part::text(repeated)],
        source: Source::new(SourceId::new("mobile:ios")?, "mobile"),
        priority: Priority::Normal,
    };

    let json_wire = CodecKind::Json.encode_frame(&frame, 512 * 1024)?;
    let gzip_wire = CodecKind::GzipJson.encode_frame(&frame, 512 * 1024)?;
    assert!(matches!(gzip_wire, WirePayload::Binary(_)));
    assert!(
        gzip_wire.len() * 10 < json_wire.len(),
        "expected >10x gzip reduction on repetitive text (json={}, gzip={})",
        json_wire.len(),
        gzip_wire.len()
    );

    let decoded: DataClientFrame = CodecKind::GzipJson.decode_frame(&gzip_wire, 512 * 1024)?;
    assert_eq!(decoded, frame);
    Ok(())
}

#[test]
fn gzip_codec_rejects_decompression_bomb_before_oom() -> TestResult {
    // 512 KiB of zeroes compresses below the 4 KiB cap on the wire yet expands 128x larger.
    let bomb_plain = vec![b'A'; 512 * 1024];
    let compressed = GzipJsonCodec.encode_bytes(&bomb_plain)?;
    assert!(compressed.len() < 4096);

    let Err(err) = GzipJsonCodec.decode_bytes(&compressed, 4096) else {
        return Err("decompression bomb exceeding cap must be rejected".into());
    };
    assert!(matches!(
        err,
        GatewayError::FrameTooLarge { max_bytes: 4096 }
    ));

    // Corrupt gzip bytes return a codec error instead of panicking.
    let bad = WirePayload::Binary(Bytes::from_static(b"not-a-valid-gzip-stream"));
    let Err(corrupt_err) = GzipJsonCodec.decode_bytes(&bad, 4096) else {
        return Err("corrupt gzip stream must error".into());
    };
    assert!(matches!(corrupt_err, GatewayError::Codec(_)));
    Ok(())
}

/// Demonstrates plugging a future custom compression or encryption layer into `WireCodec`.
struct XorEnvelopeCodec {
    key: u8,
}

impl WireCodec for XorEnvelopeCodec {
    fn subprotocol(&self) -> &'static str {
        "o-machine.v1.xor-demo"
    }

    fn encode_bytes(&self, json_bytes: &[u8]) -> Result<WirePayload> {
        let masked: Vec<u8> = json_bytes.iter().map(|b| b ^ self.key).collect();
        Ok(WirePayload::Binary(Bytes::from(masked)))
    }

    fn decode_bytes(&self, payload: &WirePayload, max_decoded_bytes: usize) -> Result<Vec<u8>> {
        let WirePayload::Binary(bytes) = payload else {
            return Err(GatewayError::Codec("expected binary payload".to_owned()));
        };
        if bytes.len() > max_decoded_bytes {
            return Err(GatewayError::FrameTooLarge {
                max_bytes: max_decoded_bytes,
            });
        }
        Ok(bytes.iter().map(|b| b ^ self.key).collect())
    }
}

#[test]
fn custom_wire_codec_plugs_into_shared_framing_helpers() -> TestResult {
    let codec = XorEnvelopeCodec { key: 0x5A };
    assert_eq!(codec.subprotocol(), "o-machine.v1.xor-demo");
    assert_eq!(JsonCodec.subprotocol(), "o-machine.v1");

    let frame = DataClientFrame::Sync {
        since_id: 42,
        limit: 100,
    };
    let wire = encode_with(&codec, &frame, 1024)?;
    assert!(matches!(wire, WirePayload::Binary(_)));
    let decoded: DataClientFrame = decode_with(&codec, &wire, 1024)?;
    assert_eq!(decoded, frame);
    Ok(())
}
