// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `SystemClock` monotonic NTP skew clamping tests.

use kernel::SystemClock;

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
