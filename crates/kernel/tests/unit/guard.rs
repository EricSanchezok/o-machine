// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Two-stage output-aware `StuckDetector` pattern tests.

use kernel::capability::{ObservedCall, StuckDetector, StuckVerdict};
use proto::capability::CapabilityCall;
use proto::event::Part;
use serde_json::json;

fn make_call(name: &str, args: serde_json::Value) -> CapabilityCall {
    CapabilityCall::new("c_1", name, args)
}

fn observe_single(
    detector: &mut StuckDetector,
    call: &CapabilityCall,
    output: &str,
    is_error: bool,
) -> StuckVerdict {
    let parts = [Part::text(output)];
    detector.observe(&[ObservedCall {
        call,
        result_parts: &parts,
        is_error,
    }])
}

#[test]
fn stuck_detector_catches_identical_streaks_and_ping_pong_cycles() {
    let mut detector = StuckDetector::new(3, 4);
    let call_a = make_call("fs__read", json!({ "q": "/etc/missing" }));
    let call_b = make_call("fs__stat", json!({ "q": "/etc/missing" }));

    assert_eq!(
        observe_single(&mut detector, &call_a, "not found", true),
        StuckVerdict::Healthy
    );
    assert_eq!(
        observe_single(&mut detector, &call_a, "not found", true),
        StuckVerdict::Healthy
    );
    assert!(matches!(
        observe_single(&mut detector, &call_a, "not found", true),
        StuckVerdict::Warn(_)
    ));
    assert!(matches!(
        observe_single(&mut detector, &call_a, "not found", true),
        StuckVerdict::Abort(_)
    ));

    // Fresh detector catches 2-cycle ping-pong oscillation A -> B -> A -> B -> A -> B -> A -> B.
    let mut ping_pong = StuckDetector::new(3, 4);
    for _ in 0..2 {
        assert_eq!(
            observe_single(&mut ping_pong, &call_a, "same-a", false),
            StuckVerdict::Healthy
        );
        assert_eq!(
            observe_single(&mut ping_pong, &call_b, "same-b", false),
            StuckVerdict::Healthy
        );
    }
    assert_eq!(
        observe_single(&mut ping_pong, &call_a, "same-a", false),
        StuckVerdict::Healthy
    );
    assert!(matches!(
        observe_single(&mut ping_pong, &call_b, "same-b", false),
        StuckVerdict::Warn(_)
    ));
    assert_eq!(
        observe_single(&mut ping_pong, &call_a, "same-a", false),
        StuckVerdict::Healthy
    );
    assert!(matches!(
        observe_single(&mut ping_pong, &call_b, "same-b", false),
        StuckVerdict::Abort(_)
    ));
}

#[test]
fn stuck_detector_permits_incremental_polling_but_catches_hung_volatile_timing_loops() {
    let mut detector = StuckDetector::new(3, 4);
    let poll_call = make_call("ws__proc", json!({ "id": "p_1", "wait_ms": 5000 }));

    // 1. Productive incremental polling: fresh `output` every step stays Healthy indefinitely.
    for step in 1..=6 {
        let payload = json!({
            "proc_id": "p_1",
            "state": "running",
            "elapsed_ms": step * 5_000,
            "silent_for_ms": 100,
            "output": format!("Compiling crate #{step}\n"),
        })
        .to_string();
        assert_eq!(
            observe_single(&mut detector, &poll_call, &payload, false),
            StuckVerdict::Healthy
        );
    }

    // 2. Hung process: empty output with ticking `elapsed_ms` / `silent_for_ms` triggers Warn -> Abort.
    let mut hung_detector = StuckDetector::new(3, 4);
    for step in 1..=4 {
        let payload = json!({
            "proc_id": "p_1",
            "state": "running",
            "elapsed_ms": step * 5_000,
            "silent_for_ms": step * 5_000,
            "output": "",
        })
        .to_string();
        let verdict = observe_single(&mut hung_detector, &poll_call, &payload, false);
        match step {
            1 | 2 => assert_eq!(verdict, StuckVerdict::Healthy),
            3 => assert!(matches!(verdict, StuckVerdict::Warn(_))),
            4 => assert!(matches!(verdict, StuckVerdict::Abort(_))),
            _ => unreachable!(),
        }
    }
}

#[test]
fn stuck_detector_scales_history_window_for_high_ping_pong_thresholds() {
    let mut detector = StuckDetector::new(18, 20);
    let call_a = make_call("net__poll", json!({ "q": "a" }));
    let call_b = make_call("net__poll", json!({ "q": "b" }));

    for cycle in 1..=20 {
        assert_eq!(
            observe_single(&mut detector, &call_a, "idle-a", false),
            StuckVerdict::Healthy
        );
        let verdict = observe_single(&mut detector, &call_b, "idle-b", false);
        match cycle {
            18 => assert!(matches!(verdict, StuckVerdict::Warn(_))),
            20 => assert!(matches!(verdict, StuckVerdict::Abort(_))),
            _ => assert_eq!(verdict, StuckVerdict::Healthy),
        }
    }
}

#[test]
fn stuck_detector_handles_plain_text_workspace_kv_headers() {
    let poll_call = make_call("ws__proc", json!({ "id": "p_1", "wait_ms": 5000 }));

    // 1. Productive incremental plain-text polling stays Healthy.
    let mut active = StuckDetector::new(3, 4);
    for step in 1..=6 {
        let out = format!(
            "proc_id=p_1 state=running owner=bot:b_1 elapsed_ms={} silent_for_ms=50 stdin_open=false\n--- output ---\nCompiling crate #{step}",
            step * 5_000
        );
        assert_eq!(
            observe_single(&mut active, &poll_call, &out, false),
            StuckVerdict::Healthy
        );
    }

    // 2. Hung process emitting ticking `elapsed_ms=` / `silent_for_ms=` with no output triggers Warn -> Abort.
    let mut hung = StuckDetector::new(3, 4);
    for step in 1..=4 {
        let out = format!(
            "proc_id=p_1 state=running owner=bot:b_1 elapsed_ms={} silent_for_ms={} stdin_open=false",
            step * 5_000,
            step * 5_000
        );
        let verdict = observe_single(&mut hung, &poll_call, &out, false);
        match step {
            1 | 2 => assert_eq!(verdict, StuckVerdict::Healthy),
            3 => assert!(matches!(verdict, StuckVerdict::Warn(_))),
            4 => assert!(matches!(verdict, StuckVerdict::Abort(_))),
            _ => unreachable!(),
        }
    }

    // 3. Repeated identical failing `exec` with jittering `elapsed_ms=` triggers Warn -> Abort.
    let exec_call = make_call("ws__exec", json!({ "cmd": "cargo test" }));
    let mut failing = StuckDetector::new(2, 3);
    for (step, ms) in [(1, 41), (2, 58), (3, 49)] {
        let out = format!(
            "state=exited exit_code=1 cwd=. elapsed_ms={ms}\n--- output ---\nerror: failed"
        );
        let verdict = observe_single(&mut failing, &exec_call, &out, false);
        match step {
            1 => assert_eq!(verdict, StuckVerdict::Healthy),
            2 => assert!(matches!(verdict, StuckVerdict::Warn(_))),
            3 => assert!(matches!(verdict, StuckVerdict::Abort(_))),
            _ => unreachable!(),
        }
    }
}
