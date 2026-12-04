// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Unit tests for incremental byte-framed [`SseDecoder`].

use oracle::sse::{MAX_SSE_EVENT_BYTES, MAX_SSE_LINE_BYTES, SseDecodeError, SseDecoder, SseEvent};

#[test]
fn sse_decoder_handles_split_utf8_crlf_comments_and_multiline_data() {
    let stream = concat!(
        ": keep-alive comment\r\n",
        "event: content_block_delta\r\n",
        "data: {\"text\":\"你好\"}\r\n",
        "\r\n",
        "data: line-1\n",
        "data: line-2\n\n",
        "data: trailing-without-final-blank"
    );
    let bytes = stream.as_bytes();

    // Feed 1 byte at a time to stress-test multi-byte UTF-8 and CRLF splits.
    let mut decoder = SseDecoder::new();
    let mut events = Vec::new();
    for b in bytes {
        assert!(decoder.push(&[*b], |ev| events.push(ev)).is_ok());
    }
    assert!(decoder.finish(|ev| events.push(ev)).is_ok());

    assert_eq!(
        events,
        vec![
            SseEvent {
                event: Some("content_block_delta".to_owned()),
                data: "{\"text\":\"你好\"}".to_owned(),
            },
            SseEvent {
                event: None,
                data: "line-1\nline-2".to_owned(),
            },
            SseEvent {
                event: None,
                data: "trailing-without-final-blank".to_owned(),
            },
        ]
    );
}

#[test]
fn sse_decoder_rejects_oversized_unterminated_line_and_event_without_oom() {
    let mut line_decoder = SseDecoder::new();
    let oversized_chunk = vec![b'a'; 1024 * 1024];
    let mut line_err = None;
    for _ in 0..8 {
        if let Err(err) = line_decoder.push(&oversized_chunk, |_| {}) {
            line_err = Some(err);
            break;
        }
    }
    assert_eq!(
        line_err,
        Some(SseDecodeError::LineTooLarge {
            limit_bytes: MAX_SSE_LINE_BYTES,
        })
    );

    let mut event_decoder = SseDecoder::new();
    let mut line_payload = b"data: ".to_vec();
    line_payload.extend(std::iter::repeat_n(b'x', 1024 * 1024));
    line_payload.push(b'\n');
    let mut event_err = None;
    for _ in 0..24 {
        if let Err(err) = event_decoder.push(&line_payload, |_| {}) {
            event_err = Some(err);
            break;
        }
    }
    assert_eq!(
        event_err,
        Some(SseDecodeError::EventTooLarge {
            limit_bytes: MAX_SSE_EVENT_BYTES,
        })
    );
}
