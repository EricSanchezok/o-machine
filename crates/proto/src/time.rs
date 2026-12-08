// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure zero-dependency UTC Gregorian calendar conversions and RFC 3339 formatting shared
//! across `kernel`, `apps/cli`, and `extensions/*`.

/// Milliseconds in one UTC day (`86_400_000`).
pub const MS_PER_DAY: i64 = 86_400_000;

/// Decomposed UTC civil date and wall-clock time derived from Unix epoch milliseconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UtcDateTime {
    /// Proleptic Gregorian year (e.g. `2026`).
    pub year: i64,
    /// Calendar month (`1..=12`).
    pub month: u32,
    /// Day of month (`1..=31`).
    pub day: u32,
    /// Hour of day (`0..=23`).
    pub hour: u32,
    /// Minute of hour (`0..=59`).
    pub minute: u32,
    /// Second of minute (`0..=59`).
    pub second: u32,
    /// Three-letter English weekday abbreviation (`"Sun"`..=`"Sat"`).
    pub weekday: &'static str,
}

impl UtcDateTime {
    /// Decomposes a Unix epoch millisecond timestamp into UTC calendar and clock components.
    #[must_use]
    pub fn from_unix_ms(epoch_ms: i64) -> Self {
        let days = epoch_ms.div_euclid(MS_PER_DAY);
        let rem_ms = epoch_ms.rem_euclid(MS_PER_DAY);
        let (year, month, day) = civil_from_days(days);
        let hour = u32::try_from(rem_ms / 3_600_000).unwrap_or(0);
        let minute = u32::try_from((rem_ms % 3_600_000) / 60_000).unwrap_or(0);
        let second = u32::try_from((rem_ms % 60_000) / 1_000).unwrap_or(0);
        Self {
            year,
            month,
            day,
            hour,
            minute,
            second,
            weekday: weekday_abbrev(days),
        }
    }
}

/// Formats a Unix epoch millisecond timestamp as RFC 3339 UTC (`YYYY-MM-DDTHH:MM:SSZ`).
#[must_use]
pub fn format_utc_rfc3339(epoch_ms: i64) -> String {
    let dt = UtcDateTime::from_unix_ms(epoch_ms);
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
        dt.year, dt.month, dt.day, dt.hour, dt.minute, dt.second
    )
}

/// Formats a Unix epoch millisecond timestamp as an ISO-8601 UTC date (`YYYY-MM-DD`).
#[must_use]
pub fn format_utc_date(epoch_ms: i64) -> String {
    let dt = UtcDateTime::from_unix_ms(epoch_ms);
    format!("{:04}-{:02}-{:02}", dt.year, dt.month, dt.day)
}

/// Converts days since `1970-01-01` into proleptic Gregorian `(year, month, day)`.
// Source: Howard Hinnant's public-domain Gregorian calendar algorithm (`civil_from_days`).
#[must_use]
pub fn civil_from_days(days_since_epoch: i64) -> (i64, u32, u32) {
    let z = days_since_epoch + 719_468;
    let era = z.div_euclid(146_097);
    let doe = u64::try_from(z - era * 146_097).unwrap_or(0);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = i64::try_from(yoe).unwrap_or(0) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = u32::try_from(doy - (153 * mp + 2) / 5 + 1).unwrap_or(1);
    let month = u32::try_from(if mp < 10 { mp + 3 } else { mp - 9 }).unwrap_or(1);
    (y + i64::from(month <= 2), month, day)
}

/// Converts a proleptic Gregorian `(year, month, day)` date into days since `1970-01-01`.
// Source: Howard Hinnant's public-domain Gregorian calendar algorithm (`days_from_civil`).
#[must_use]
pub fn days_from_civil(year: i32, month: u32, day: u32) -> i64 {
    let y = i64::from(year) - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let m = i64::from(month);
    let d = i64::from(day);
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

const fn weekday_abbrev(days_since_epoch: i64) -> &'static str {
    // 1970-01-01 was Thursday (4).
    match (days_since_epoch + 4).rem_euclid(7) {
        0 => "Sun",
        1 => "Mon",
        2 => "Tue",
        3 => "Wed",
        4 => "Thu",
        5 => "Fri",
        _ => "Sat",
    }
}
