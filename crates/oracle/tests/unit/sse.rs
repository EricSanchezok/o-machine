// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Unit tests for incremental byte-framed [`SseDecoder`].

use oracle::sse::{SseDecoder, SseEvent};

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
        decoder.push(&[*b], |ev| events.push(ev));
    }
    decoder.finish(|ev| events.push(ev));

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
