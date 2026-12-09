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

/// Formats a Unix epoch millisecond timestamp as RFC 3339 UTC with three-letter English weekday
/// (`YYYY-MM-DDTHH:MM:SSZ (Day)`), e.g. `2026-12-08T15:55:48Z (Tue)`.
#[must_use]
pub fn format_utc_rfc3339_with_weekday(epoch_ms: i64) -> String {
    let dt = UtcDateTime::from_unix_ms(epoch_ms);
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z ({})",
        dt.year, dt.month, dt.day, dt.hour, dt.minute, dt.second, dt.weekday
    )
}

/// Formats a Unix epoch millisecond timestamp as an ISO-8601 UTC date (`YYYY-MM-DD`).
#[must_use]
pub fn format_utc_date(epoch_ms: i64) -> String {
    let dt = UtcDateTime::from_unix_ms(epoch_ms);
    format!("{:04}-{:02}-{:02}", dt.year, dt.month, dt.day)
}

/// Returns `true` when `(year, month, day)` is a valid 4-digit proleptic Gregorian calendar date.
#[must_use]
pub const fn is_valid_civil_date(year: i32, month: u32, day: u32) -> bool {
    if year < 1 || year > 9999 || month < 1 || month > 12 || day == 0 {
        return false;
    }
    let leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
    let max_day = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => 0,
    };
    day <= max_day
}

/// Parses an ISO-8601 date (`YYYY-MM-DD`) or RFC 3339 timestamp (`YYYY-MM-DDTHH:MM[:SS[.fff]](Z|±HH:MM)`)
/// into Unix epoch milliseconds.
///
/// For date-only inputs (`YYYY-MM-DD`), `date_end_of_day = false` resolves to `00:00:00.000Z`
/// (inclusive lower bound) and `date_end_of_day = true` resolves to `23:59:59.999Z`
/// (inclusive upper bound).
pub fn parse_utc_date_or_rfc3339_ms(raw: &str, date_end_of_day: bool) -> Result<i64, String> {
    let s = raw.trim();
    let bytes = s.as_bytes();
    if bytes.len() < 10
        || bytes[4] != b'-'
        || bytes[7] != b'-'
        || !bytes[0..4].iter().all(u8::is_ascii_digit)
        || !bytes[5..7].iter().all(u8::is_ascii_digit)
        || !bytes[8..10].iter().all(u8::is_ascii_digit)
    {
        return Err(format!(
            "invalid ISO date or RFC 3339 timestamp '{raw}' (expected YYYY-MM-DD or YYYY-MM-DDTHH:MM:SSZ)"
        ));
    }

    let year: i32 = s[0..4]
        .parse()
        .map_err(|_| format!("invalid year in '{raw}'"))?;
    let month: u32 = s[5..7]
        .parse()
        .map_err(|_| format!("invalid month in '{raw}'"))?;
    let day: u32 = s[8..10]
        .parse()
        .map_err(|_| format!("invalid day in '{raw}'"))?;
    if !is_valid_civil_date(year, month, day) {
        return Err(format!("invalid calendar date in '{raw}'"));
    }

    let base_day_ms = days_from_civil(year, month, day)
        .checked_mul(MS_PER_DAY)
        .ok_or_else(|| format!("timestamp overflow in '{raw}'"))?;

    if bytes.len() == 10 {
        return Ok(if date_end_of_day {
            base_day_ms.saturating_add(MS_PER_DAY - 1)
        } else {
            base_day_ms
        });
    }

    let sep = bytes[10];
    if sep != b'T' && sep != b't' && sep != b' ' {
        return Err(format!(
            "invalid date/time separator in '{raw}' (expected 'T' or space)"
        ));
    }
    let time_and_tz = &s[11..];
    let (time_ms, tz_offset_ms) = parse_time_and_offset(time_and_tz, raw)?;
    base_day_ms
        .checked_add(time_ms)
        .and_then(|v| v.checked_sub(tz_offset_ms))
        .ok_or_else(|| format!("timestamp overflow in '{raw}'"))
}

fn parse_time_and_offset(rest: &str, raw: &str) -> Result<(i64, i64), String> {
    let b = rest.as_bytes();
    if b.len() < 5
        || b[2] != b':'
        || !b[0..2].iter().all(u8::is_ascii_digit)
        || !b[3..5].iter().all(u8::is_ascii_digit)
    {
        return Err(format!("invalid time component in '{raw}'"));
    }
    let hour: i64 = rest[0..2]
        .parse()
        .map_err(|_| format!("invalid hour in '{raw}'"))?;
    let minute: i64 = rest[3..5]
        .parse()
        .map_err(|_| format!("invalid minute in '{raw}'"))?;
    if !(0..24).contains(&hour) || !(0..60).contains(&minute) {
        return Err(format!("time out of range in '{raw}'"));
    }

    let mut idx = 5;
    let mut second: i64 = 0;
    let mut millis: i64 = 0;

    if b.get(idx) == Some(&b':') {
        if b.len() < idx + 3 || !b[idx + 1..idx + 3].iter().all(u8::is_ascii_digit) {
            return Err(format!("invalid seconds component in '{raw}'"));
        }
        second = rest[idx + 1..idx + 3]
            .parse()
            .map_err(|_| format!("invalid second in '{raw}'"))?;
        if !(0..60).contains(&second) {
            return Err(format!("seconds out of range in '{raw}'"));
        }
        idx += 3;

        if b.get(idx) == Some(&b'.') {
            idx += 1;
            let frac_start = idx;
            while idx < b.len() && b[idx].is_ascii_digit() {
                idx += 1;
            }
            let frac_len = idx - frac_start;
            if frac_len == 0 {
                return Err(format!("empty fractional seconds in '{raw}'"));
            }
            let mut scale = 100_i64;
            for &digit in &b[frac_start..frac_start + frac_len.min(3)] {
                millis += i64::from(digit - b'0') * scale;
                scale /= 10;
            }
        }
    }

    let tz_offset_ms = parse_tz_offset(&rest[idx..], raw)?;
    let time_ms = hour * 3_600_000 + minute * 60_000 + second * 1_000 + millis;
    Ok((time_ms, tz_offset_ms))
}

fn parse_tz_offset(tz: &str, raw: &str) -> Result<i64, String> {
    if tz.is_empty() || tz == "Z" || tz == "z" {
        return Ok(0);
    }
    let b = tz.as_bytes();
    let sign: i64 = match b.first() {
        Some(b'+') => 1,
        Some(b'-') => -1,
        _ => return Err(format!("invalid timezone offset in '{raw}'")),
    };
    if b.len() != 6
        || b[3] != b':'
        || !b[1..3].iter().all(u8::is_ascii_digit)
        || !b[4..6].iter().all(u8::is_ascii_digit)
    {
        return Err(format!(
            "invalid timezone offset in '{raw}' (expected Z or ±HH:MM)"
        ));
    }
    let tz_hour: i64 = tz[1..3]
        .parse()
        .map_err(|_| format!("invalid timezone hour in '{raw}'"))?;
    let tz_min: i64 = tz[4..6]
        .parse()
        .map_err(|_| format!("invalid timezone minute in '{raw}'"))?;
    if !(0..24).contains(&tz_hour) || !(0..60).contains(&tz_min) {
        return Err(format!("timezone offset out of range in '{raw}'"));
    }
    Ok(sign * (tz_hour * 60 + tz_min) * 60_000)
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
