// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use bytes::Bytes;
use om_ext_embodied::{MediaFrameCodec, MediaFrameHeader, MediaKindByte, OMBF_MAGIC, OMBF_VERSION};

use crate::TestResult;

#[test]
fn ombf_binary_frame_round_trip_and_validation() -> TestResult {
    let header = MediaFrameHeader {
        frame_id: "frm_42".to_owned(),
        stream_id: "primary_rgb".to_owned(),
        sequence: 99,
        timestamp_ms: 1_796_738_000_120,
        mime: "image/jpeg".to_owned(),
        width: Some(512),
        height: Some(288),
    };
    let payload = b"\xff\xd8\xff\xe0MOCK_JPEG_BYTES\xff\xd9";
    let encoded = MediaFrameCodec::encode(&header, MediaKindByte::Image, payload)?;
    assert_eq!(&encoded[..4], OMBF_MAGIC);
    assert_eq!(encoded[4], OMBF_VERSION);
    assert_eq!(encoded[5], MediaKindByte::Image as u8);

    let decoded = MediaFrameCodec::decode(&encoded)?;
    assert_eq!(decoded.media_kind, MediaKindByte::Image);
    assert_eq!(decoded.header, header);
    assert_eq!(decoded.payload.as_ref(), payload);

    assert!(MediaFrameCodec::decode(&Bytes::from_static(b"NOPE\x01\x01\x00\x02{}")).is_err());
    assert!(MediaFrameCodec::decode(&Bytes::from_static(b"OMBF\x09\x01\x00\x02{}")).is_err());
    assert!(MediaFrameCodec::decode(&Bytes::from_static(b"OMBF\x01\x77\x00\x02{}")).is_err());
    assert!(MediaFrameCodec::decode(&Bytes::from_static(b"OMBF\x01")).is_err());
    Ok(())
}
