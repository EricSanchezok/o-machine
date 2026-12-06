// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Unit tests for `host::process` bounded non-UTF-8 pipe draining and jittered backoff.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use host::process::{compute_jittered_backoff, spawn_bounded_pipe_drain};
use tokio::io::AsyncWriteExt as _;

use crate::TestResult;

#[tokio::test]
async fn bounded_pipe_drain_survives_invalid_utf8_and_megabyte_unbroken_lines() -> TestResult {
    let (mut writer, reader) = tokio::io::duplex(4096);
    let ring: Arc<Mutex<VecDeque<String>>> = Arc::new(Mutex::new(VecDeque::new()));
    let handle = spawn_bounded_pipe_drain(
        "test-ext".to_owned(),
        "stderr",
        reader,
        Some((Arc::clone(&ring), 4)),
        128,
    );

    // 1. Non-UTF-8 bytes MUST NOT terminate the drain task (C5 regression guard).
    writer.write_all(b"invalid-\xff\xfe-bytes\n").await?;

    // 2. Unbroken 2 MiB line without newline MUST NOT OOM or stall the writer.
    let chunk = vec![b'X'; 64 * 1024];
    for _ in 0..32 {
        writer.write_all(&chunk).await?;
    }
    writer.write_all(b"\n").await?;

    // 3. Subsequent valid line MUST still be drained cleanly.
    writer.write_all(b"after-storm-ok\n").await?;
    drop(writer);
    handle.await?;

    let lines: Vec<String> = ring
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .cloned()
        .collect();
    assert_eq!(lines.len(), 3);
    assert!(lines[0].contains("invalid-"));
    assert!(lines[1].ends_with("...[truncated]"));
    assert!(lines[1].len() <= 128 + "...[truncated]".len());
    assert_eq!(lines[2], "after-storm-ok");
    Ok(())
}

#[test]
fn compute_jittered_backoff_respects_bounds() {
    for (failures, min_ms, max_ms) in [
        (1, 500, 1_000),
        (2, 1_000, 2_000),
        (3, 2_000, 4_000),
        (7, 30_000, 60_000),
        (12, 30_000, 60_000),
    ] {
        for _ in 0..8 {
            let ms = compute_jittered_backoff(failures, 1_000, 60_000).as_millis();
            assert!(
                (min_ms..=max_ms).contains(&ms),
                "failures={failures} produced {ms}ms outside [{min_ms}, {max_ms}]"
            );
        }
    }
    // Small base_ms below the 250ms floor clamps low to ceiling (exact 100ms).
    assert_eq!(compute_jittered_backoff(1, 100, 1_000).as_millis(), 100);
}
