// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Two-stage `StuckDetector` pattern tests.

use kernel::capability::{StuckDetector, StuckVerdict};
use proto::capability::CapabilityCall;
use serde_json::json;

fn make_call(name: &str, arg: &str) -> CapabilityCall {
    CapabilityCall {
        call_id: "c_1".to_owned(),
        name: name.to_owned(),
        args: json!({ "q": arg }),
    }
}

#[test]
fn stuck_detector_catches_identical_streaks_and_ping_pong_cycles() {
    let mut detector = StuckDetector::new(3, 4);
    let call_a = vec![make_call("fs__read", "/etc/missing")];
    let call_b = vec![make_call("fs__stat", "/etc/missing")];

    assert_eq!(detector.observe(&call_a, true), StuckVerdict::Healthy);
    assert_eq!(detector.observe(&call_a, true), StuckVerdict::Healthy);
    assert!(matches!(
        detector.observe(&call_a, true),
        StuckVerdict::Warn(_)
    ));
    assert!(matches!(
        detector.observe(&call_a, true),
        StuckVerdict::Abort(_)
    ));

    // Fresh detector catches 2-cycle ping-pong oscillation A -> B -> A -> B -> A -> B -> A -> B.
    let mut ping_pong = StuckDetector::new(3, 4);
    for _ in 0..2 {
        assert_eq!(ping_pong.observe(&call_a, false), StuckVerdict::Healthy);
        assert_eq!(ping_pong.observe(&call_b, false), StuckVerdict::Healthy);
    }
    assert_eq!(ping_pong.observe(&call_a, false), StuckVerdict::Healthy);
    assert!(matches!(
        ping_pong.observe(&call_b, false),
        StuckVerdict::Warn(_)
    ));
    assert_eq!(ping_pong.observe(&call_a, false), StuckVerdict::Healthy);
    assert!(matches!(
        ping_pong.observe(&call_b, false),
        StuckVerdict::Abort(_)
    ));
}

#[test]
fn stuck_detector_scales_history_window_for_high_ping_pong_thresholds() {
    let mut detector = StuckDetector::new(18, 20);
    let call_a = vec![make_call("net__poll", "a")];
    let call_b = vec![make_call("net__poll", "b")];

    for cycle in 1..=20 {
        assert_eq!(detector.observe(&call_a, false), StuckVerdict::Healthy);
        let verdict = detector.observe(&call_b, false);
        match cycle {
            18 => assert!(matches!(verdict, StuckVerdict::Warn(_))),
            20 => assert!(matches!(verdict, StuckVerdict::Abort(_))),
            _ => assert_eq!(verdict, StuckVerdict::Healthy),
        }
    }
}
