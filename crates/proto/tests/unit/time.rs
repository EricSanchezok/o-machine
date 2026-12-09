// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure zero-dependency UTC Gregorian calendar conversion and RFC 3339 formatting tests.

use proto::time::{
    MS_PER_DAY, UtcDateTime, civil_from_days, days_from_civil, format_utc_date, format_utc_rfc3339,
    format_utc_rfc3339_with_weekday, is_valid_civil_date, parse_utc_date_or_rfc3339_ms,
};

use crate::TestResult;

#[test]
fn utc_calendar_conversions_handle_epoch_leap_days_and_round_trip() {
    assert_eq!(format_utc_rfc3339(0), "1970-01-01T00:00:00Z");
    assert_eq!(
        format_utc_rfc3339_with_weekday(0),
        "1970-01-01T00:00:00Z (Thu)"
    );
    assert_eq!(format_utc_date(0), "1970-01-01");
    assert_eq!(UtcDateTime::from_unix_ms(0).weekday, "Thu");

    // 2024-02-29T23:59:59Z (leap day, Thursday).
    let leap_days = days_from_civil(2024, 2, 29);
    assert_eq!(civil_from_days(leap_days), (2024, 2, 29));
    let leap_ms = leap_days * MS_PER_DAY + 23 * 3_600_000 + 59 * 60_000 + 59_000;
    assert_eq!(format_utc_rfc3339(leap_ms), "2024-02-29T23:59:59Z");
    assert_eq!(
        format_utc_rfc3339_with_weekday(leap_ms),
        "2024-02-29T23:59:59Z (Thu)"
    );
    assert_eq!(UtcDateTime::from_unix_ms(leap_ms).weekday, "Thu");

    // Pre-epoch negative timestamp: 1969-12-31T23:59:59Z (Wednesday).
    let pre_epoch_ms = -1_000;
    assert_eq!(format_utc_rfc3339(pre_epoch_ms), "1969-12-31T23:59:59Z");
    assert_eq!(UtcDateTime::from_unix_ms(pre_epoch_ms).weekday, "Wed");

    // 2100 is not a Gregorian leap year; day after 2100-02-28 is 2100-03-01.
    let feb28_2100 = days_from_civil(2100, 2, 28);
    assert_eq!(civil_from_days(feb28_2100 + 1), (2100, 3, 1));
    assert!(is_valid_civil_date(2024, 2, 29));
    assert!(!is_valid_civil_date(2100, 2, 29));
    assert!(!is_valid_civil_date(2026, 4, 31));
    assert!(!is_valid_civil_date(2026, 13, 1));
}

#[test]
fn parse_utc_date_or_rfc3339_handles_bounds_offsets_fractions_and_invalid_inputs() -> TestResult {
    let day_start = parse_utc_date_or_rfc3339_ms("2026-12-08", false)?;
    let day_end = parse_utc_date_or_rfc3339_ms("2026-12-08", true)?;
    assert_eq!(format_utc_rfc3339(day_start), "2026-12-08T00:00:00Z");
    assert_eq!(day_end - day_start, MS_PER_DAY - 1);

    // RFC 3339 with positive/negative timezone offsets and fractional seconds.
    let utc_exact = parse_utc_date_or_rfc3339_ms("2026-12-08T01:30:15.25Z", false)?;
    let shanghai = parse_utc_date_or_rfc3339_ms("2026-12-08T09:30:15.250+08:00", false)?;
    let ny = parse_utc_date_or_rfc3339_ms("2026-12-07T20:30:15.25-05:00", false)?;
    assert_eq!(utc_exact, shanghai);
    assert_eq!(utc_exact, ny);
    assert_eq!(utc_exact % 1_000, 250);
    assert_eq!(format_utc_rfc3339(utc_exact), "2026-12-08T01:30:15Z");

    // Bare datetime defaults cleanly to UTC.
    let bare = parse_utc_date_or_rfc3339_ms("2026-12-08T01:30", false)?;
    assert_eq!(format_utc_rfc3339(bare), "2026-12-08T01:30:00Z");

    // Invalid dates, times, and trailing garbage are rejected.
    for bad in [
        "",
        "2026-02-29",
        "2026-13-01",
        "2026-12-08T25:00:00Z",
        "2026-12-08T10:60:00Z",
        "2026-12-08T10:00:00+25:00",
        "2026-12-08T10:00:00UTC",
        "2026-12-08T10:00:00.",
        "2026-12-08T10:30.5Z",
        "not-a-date",
    ] {
        assert!(
            parse_utc_date_or_rfc3339_ms(bad, false).is_err(),
            "expected '{bad}' to be rejected"
        );
    }
    Ok(())
}
