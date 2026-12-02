// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `SystemClock` monotonic NTP skew clamping and `ManualClock` deterministic virtual time.

use kernel::{Clock, ManualClock, SystemClock};

#[test]
fn system_clock_clamps_backward_skews_and_negative_floors() {
    let neg_floor = SystemClock::with_floor(-500);
    let baseline = neg_floor.now_ms();
    assert!(baseline > 0);

    // Seed floor 60 seconds ahead of current wall-clock to simulate an OS NTP step backward.
    let future_floor = baseline + 60_000;
    let skewed = SystemClock::with_floor(future_floor);
    assert_eq!(skewed.now_ms(), future_floor);
    assert_eq!(skewed.now_ms(), future_floor);
}

#[test]
fn manual_clock_advances_saturatingly_and_never_regresses() {
    let clock = ManualClock::new(-10);
    assert_eq!(clock.now_ms(), 0);
    assert_eq!(clock.advance_ms(1_500), 1_500);
    assert_eq!(clock.advance_ms(-200), 1_500);
    assert_eq!(clock.set_ms(900), 1_500);
    assert_eq!(clock.set_ms(5_000), 5_000);
    assert_eq!(clock.advance_ms(i64::MAX), i64::MAX);

    let as_trait: &dyn Clock = &clock;
    assert_eq!(as_trait.now_ms(), i64::MAX);
}
