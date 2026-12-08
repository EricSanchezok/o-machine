// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure zero-dependency UTC Gregorian calendar conversion and RFC 3339 formatting tests.

use proto::time::{
    MS_PER_DAY, UtcDateTime, civil_from_days, days_from_civil, format_utc_date, format_utc_rfc3339,
};

#[test]
fn utc_calendar_conversions_handle_epoch_leap_days_and_round_trip() {
    assert_eq!(format_utc_rfc3339(0), "1970-01-01T00:00:00Z");
    assert_eq!(format_utc_date(0), "1970-01-01");
    assert_eq!(UtcDateTime::from_unix_ms(0).weekday, "Thu");

    // 2024-02-29T23:59:59Z (leap day, Thursday).
    let leap_days = days_from_civil(2024, 2, 29);
    assert_eq!(civil_from_days(leap_days), (2024, 2, 29));
    let leap_ms = leap_days * MS_PER_DAY + 23 * 3_600_000 + 59 * 60_000 + 59_000;
    assert_eq!(format_utc_rfc3339(leap_ms), "2024-02-29T23:59:59Z");
    assert_eq!(UtcDateTime::from_unix_ms(leap_ms).weekday, "Thu");

    // Pre-epoch negative timestamp: 1969-12-31T23:59:59Z (Wednesday).
    let pre_epoch_ms = -1_000;
    assert_eq!(format_utc_rfc3339(pre_epoch_ms), "1969-12-31T23:59:59Z");
    assert_eq!(UtcDateTime::from_unix_ms(pre_epoch_ms).weekday, "Wed");

    // 2100 is not a Gregorian leap year; day after 2100-02-28 is 2100-03-01.
    let feb28_2100 = days_from_civil(2100, 2, 28);
    assert_eq!(civil_from_days(feb28_2100 + 1), (2100, 3, 1));
}
