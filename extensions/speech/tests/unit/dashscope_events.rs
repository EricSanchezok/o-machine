// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

#[path = "../../src/providers/dashscope/events.rs"]
mod events;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use events::{AudioEvents, MAX_EVENT_BYTES, MAX_STREAM_BYTES};
use om_ext_speech::wave::InvalidWave;

const RECORD: &[u8] = b"data: {\"output\":{\"audio\":{\"data\":\"AQIDBA==\"}}}\r\n\r\n";
const STOP: &[u8] =
    b"data:{\"output\":{\"finish_reason\":\"stop\",\"audio\":{\"data\":\"\",\"url\":\"ignored\"}}}";

#[test]
fn transport_boundaries_do_not_split_base64_or_duplicate_pcm() -> Result<(), InvalidWave> {
    let input = [
        b"id:1\nevent:result\r\n:comment\n".as_slice(),
        RECORD,
        RECORD,
        STOP,
    ]
    .concat();
    for split in 0..=input.len() {
        let mut decoder = AudioEvents::default();
        let mut audio = vec![];
        decoder.push(&input[..split], &mut audio)?;
        decoder.push(&input[split..], &mut audio)?;
        decoder.finish(&mut audio)?;
        assert_eq!(audio, [1, 2, 3, 4, 1, 2, 3, 4]);
    }
    Ok(())
}

#[test]
fn missing_stop_invalid_payloads_and_post_stop_data_are_rejected() {
    for malformed in [
        RECORD.to_vec(),
        [RECORD, b"data:{\"output\":{\"finish_reason\":\"length\"}}"].concat(),
        [
            RECORD,
            b"data:{\"output\":{\"audio\":{\"data\":\"?\"}}}\n",
            STOP,
        ]
        .concat(),
        [
            RECORD,
            b"data:{\"code\":\"bad\",\"output\":{\"finish_reason\":\"stop\"}}",
        ]
        .concat(),
        [RECORD, STOP, b"\n", RECORD].concat(),
        [RECORD, b"data:{\"output\":"].concat(),
        vec![b'X'; MAX_EVENT_BYTES + 1],
    ] {
        let mut decoder = AudioEvents::default();
        let mut audio = vec![];
        assert!(
            decoder
                .push(&malformed, &mut audio)
                .and_then(|()| decoder.finish(&mut audio))
                .is_err()
        );
    }
    let mut full = vec![0; super::wave::MAX_PLAYBACK_BYTES - 1];
    let mut decoder = AudioEvents::default();
    assert!(decoder.push(RECORD, &mut full).is_err());
    assert!(MAX_STREAM_BYTES > RECORD.len());

    // Cumulative decoded size remains bounded even when the caller drains emitted PCM.
    let chunk = format!(
        "data:{{\"output\":{{\"audio\":{{\"data\":\"{}\"}}}}}}\n",
        STANDARD.encode(vec![0u8; 300_000])
    );
    let mut drained = AudioEvents::default();
    let mut scratch = Vec::new();
    for _ in 0..4 {
        assert!(drained.push(chunk.as_bytes(), &mut scratch).is_ok());
        scratch.clear();
    }
    assert!(drained.push(chunk.as_bytes(), &mut scratch).is_err());
    assert!(scratch.is_empty());
}
