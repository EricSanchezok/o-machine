// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure-Rust calendar, IANA timezone (`jiff` with bundled TZDB), DST-safe 5-field cron stepping,
//! quiet-hours deferral math, and duration formatting for `om-ext-scheduler`.

use std::str::FromStr as _;

use jiff::Timestamp;
use jiff::civil::{Date, DateTime, Time, Weekday};
use jiff::tz::{AmbiguousOffset, TimeZone};

use crate::config::{SchedulerRuntimeConfig, parse_hh_mm};
use crate::contract::{
    AT_PAST_TOLERANCE_MS, DEFAULT_IDLE_COOLDOWN_SECS, DEFAULT_SIGNAL_COOLDOWN_SECS, QuietPolicy,
    Result, SchedulerError, TriggerInput, TriggerSpec, format_duration_compact,
    validate_signal_trigger_pattern,
};

/// Maximum forward horizon scanned when searching for the next matching cron instant (`4` years
/// + buffer to span leap years including Feb 29 schedules).
const MAX_CRON_SEARCH_YEARS: i16 = 5;

/// Parsed 24-hour quiet-hours window in minutes since local midnight (`0..1440`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QuietWindow {
    /// Inclusive start minute (`0..1440`).
    pub start_min: u16,
    /// Exclusive end minute (`0..1440`).
    pub end_min: u16,
}

impl QuietWindow {
    /// Parses a [`QuietWindow`] from `"HH:MM"` start and end labels.
    pub fn from_hh_mm(start: &str, end: &str) -> Result<Self> {
        let (sh, sm) = parse_hh_mm(start)?;
        let (eh, em) = parse_hh_mm(end)?;
        let start_min = u16::from(sh) * 60 + u16::from(sm);
        let end_min = u16::from(eh) * 60 + u16::from(em);
        if start_min == end_min {
            return Err(SchedulerError::InvalidArgument(
                "quiet_hours_start and quiet_hours_end cannot be identical".to_owned(),
            ));
        }
        Ok(Self { start_min, end_min })
    }

    /// Returns `true` when `minute_of_day` (`0..1440`) falls inside `[start, end)`.
    #[must_use]
    pub const fn contains_minute(self, minute_of_day: u16) -> bool {
        if self.start_min < self.end_min {
            minute_of_day >= self.start_min && minute_of_day < self.end_min
        } else {
            // Cross-midnight window (e.g. 23:00-08:00).
            minute_of_day >= self.start_min || minute_of_day < self.end_min
        }
    }

    /// Returns `(hour, minute)` of `end_min`.
    #[must_use]
    pub const fn end_hm(self) -> (i8, i8) {
        #[allow(clippy::cast_possible_truncation)]
        let h = (self.end_min / 60) as i8;
        #[allow(clippy::cast_possible_truncation)]
        let m = (self.end_min % 60) as i8;
        (h, m)
    }

    /// Returns `(hour, minute)` of `start_min`.
    #[must_use]
    pub const fn start_hm(self) -> (i8, i8) {
        #[allow(clippy::cast_possible_truncation)]
        let h = (self.start_min / 60) as i8;
        #[allow(clippy::cast_possible_truncation)]
        let m = (self.start_min % 60) as i8;
        (h, m)
    }
}

/// Returns current wall-clock Unix epoch timestamp in milliseconds.
#[must_use]
pub fn now_ms() -> i64 {
    Timestamp::now().as_millisecond()
}

/// Parses an explicit IANA timezone name (e.g. `"Asia/Shanghai"`, `"America/New_York"`, `"UTC"`).
pub fn parse_timezone(name: &str) -> Result<TimeZone> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err(SchedulerError::InvalidArgument(
            "timezone name must not be empty".to_owned(),
        ));
    }
    TimeZone::get(trimmed).map_err(|err| {
        SchedulerError::InvalidArgument(format!("unknown IANA timezone '{trimmed}': {err}"))
    })
}

/// Resolves the effective `(TimeZone, iana_name)` from optional config override, falling back to
/// the host OS local IANA timezone and finally `"UTC"`.
pub fn resolve_effective_timezone(configured: Option<&str>) -> Result<(TimeZone, String)> {
    if let Some(raw) = configured.map(str::trim).filter(|s| !s.is_empty()) {
        let tz = parse_timezone(raw)?;
        let canonical = tz.iana_name().unwrap_or(raw).to_owned();
        return Ok((tz, canonical));
    }
    let sys = TimeZone::system();
    if let Some(name) = sys.iana_name() {
        return Ok((sys.clone(), name.to_owned()));
    }
    Ok((TimeZone::UTC, "UTC".to_owned()))
}

/// Parses an RFC 3339 timestamp string into Unix epoch milliseconds.
pub fn parse_rfc3339_ms(raw: &str) -> Result<i64> {
    let trimmed = raw.trim();
    let ts = Timestamp::from_str(trimmed).map_err(|err| {
        SchedulerError::InvalidArgument(format!(
            "invalid RFC 3339 timestamp '{trimmed}' (expected e.g. '2026-12-16T09:00:00+08:00'): {err}"
        ))
    })?;
    Ok(ts.as_millisecond())
}

/// Formats a UTC millisecond timestamp as RFC 3339 in `tz` (`"2026-12-16T09:00:00+08:00"`).
#[must_use]
pub fn format_rfc3339_in_tz(ms: i64, tz: &TimeZone) -> String {
    let Ok(ts) = Timestamp::from_millisecond(ms) else {
        return ms.to_string();
    };
    let zdt = ts.to_zoned_datetime(tz.clone());
    zdt.strftime("%Y-%m-%dT%H:%M:%S%:z").to_string()
}

/// Formats a UTC millisecond timestamp as a rich human-readable local clock line for `Zone 3A`
/// (`"2026-12-08 (Tue) 18:45 Asia/Shanghai (UTC+08:00)"`).
#[must_use]
pub fn format_human_local(ms: i64, tz: &TimeZone, tz_name: &str) -> String {
    let Ok(ts) = Timestamp::from_millisecond(ms) else {
        return format!("{ms} {tz_name}");
    };
    let zdt = ts.to_zoned_datetime(tz.clone());
    let day = short_weekday(zdt.weekday());
    let offset = zdt.strftime("%:z").to_string();
    let date_time = zdt.strftime("%Y-%m-%d").to_string();
    let hm = zdt.strftime("%H:%M").to_string();
    format!("{date_time} ({day}) {hm} {tz_name} (UTC{offset})")
}

/// Formats a UTC millisecond timestamp compactly for `Zone 3A` list rows (`"2026-12-11 Fri 17:00"`).
#[must_use]
pub fn format_compact_local(ms: i64, tz: &TimeZone) -> String {
    let Ok(ts) = Timestamp::from_millisecond(ms) else {
        return ms.to_string();
    };
    let zdt = ts.to_zoned_datetime(tz.clone());
    let day = short_weekday(zdt.weekday());
    format!(
        "{} {day} {}",
        zdt.strftime("%Y-%m-%d"),
        zdt.strftime("%H:%M")
    )
}

/// Evaluates whether `ms` lies inside `window` in `tz`.
#[must_use]
pub fn is_in_quiet_hours(ms: i64, tz: &TimeZone, window: QuietWindow) -> bool {
    let Ok(ts) = Timestamp::from_millisecond(ms) else {
        return false;
    };
    let zdt = ts.to_zoned_datetime(tz.clone());
    let minute = u16::try_from(zdt.time().hour()).unwrap_or(0) * 60
        + u16::try_from(zdt.time().minute()).unwrap_or(0);
    window.contains_minute(minute)
}

/// Applies `quiet_policy = Defer` when `quiet_hours_enabled` is true and `ms` lands inside `window`.
///
/// Returns `(effective_ms, deferred)`.
#[must_use]
pub fn apply_quiet_deferral(
    ms: i64,
    tz: &TimeZone,
    cfg: &SchedulerRuntimeConfig,
    quiet_policy: Option<QuietPolicy>,
) -> (i64, bool) {
    if !cfg.quiet_hours_enabled || quiet_policy != Some(QuietPolicy::Defer) {
        return (ms, false);
    }
    let Ok(window) = QuietWindow::from_hh_mm(&cfg.quiet_hours_start, &cfg.quiet_hours_end) else {
        return (ms, false);
    };
    defer_out_of_quiet_hours(ms, tz, window)
}

/// If `ms` falls inside `window` in `tz`, shifts it cleanly to the next `window.end` civil time,
/// resolving DST fall-back repeated hours via `earlier()` then `later()`.
#[must_use]
pub fn defer_out_of_quiet_hours(ms: i64, tz: &TimeZone, window: QuietWindow) -> (i64, bool) {
    let Ok(ts) = Timestamp::from_millisecond(ms) else {
        return (ms, false);
    };
    let zdt = ts.to_zoned_datetime(tz.clone());
    let minute = u16::try_from(zdt.time().hour()).unwrap_or(0) * 60
        + u16::try_from(zdt.time().minute()).unwrap_or(0);
    if !window.contains_minute(minute) {
        return (ms, false);
    }

    let (eh, em) = window.end_hm();
    let end_time = Time::constant(eh, em, 0, 0);
    let target_date = if minute < window.end_min {
        zdt.date()
    } else {
        zdt.date().tomorrow().unwrap_or_else(|_| zdt.date())
    };
    match resolve_next_civil_boundary_ms(tz, target_date, end_time, ms) {
        Some(resolved) => (resolved, true),
        None => (ms, false),
    }
}

/// Computes the next quiet-hours state transition instant (either entering or leaving `window`),
/// resolving DST fall-back repeated hours via `earlier()` then `later()`.
#[must_use]
pub fn next_quiet_boundary_ms(ms: i64, tz: &TimeZone, window: QuietWindow) -> Option<i64> {
    let ts = Timestamp::from_millisecond(ms).ok()?;
    let zdt = ts.to_zoned_datetime(tz.clone());
    let minute =
        u16::try_from(zdt.time().hour()).ok()? * 60 + u16::try_from(zdt.time().minute()).ok()?;
    let active = window.contains_minute(minute);
    let (target_min, (th, tm)) = if active {
        (window.end_min, window.end_hm())
    } else {
        (window.start_min, window.start_hm())
    };
    let target_date = if minute < target_min {
        zdt.date()
    } else {
        zdt.date().tomorrow().ok()?
    };
    resolve_next_civil_boundary_ms(tz, target_date, Time::constant(th, tm, 0, 0), ms)
}

/// Resolves `(date, time)` in `tz` to the earliest instant strictly greater than `after_ms`.
///
/// On DST fall-back folds, checks `earlier()` first and falls through to `later()` when `after_ms`
/// has already passed the earlier occurrence; on gaps and unambiguous times uses `compatible()`.
/// If neither instant on `date` is strictly after `after_ms`, checks `date.tomorrow()`.
fn resolve_next_civil_boundary_ms(
    tz: &TimeZone,
    date: Date,
    time: Time,
    after_ms: i64,
) -> Option<i64> {
    for candidate_date in [Some(date), date.tomorrow().ok()] {
        let Some(d) = candidate_date else {
            continue;
        };
        let amb = tz.to_ambiguous_timestamp(DateTime::from_parts(d, time));
        match amb.offset() {
            AmbiguousOffset::Fold { .. } => {
                if let Ok(earlier) = amb.earlier() {
                    let earlier_ms = earlier.as_millisecond();
                    if earlier_ms > after_ms {
                        return Some(earlier_ms);
                    }
                }
                if let Ok(later) = amb.later() {
                    let later_ms = later.as_millisecond();
                    if later_ms > after_ms {
                        return Some(later_ms);
                    }
                }
            }
            AmbiguousOffset::Unambiguous { .. } | AmbiguousOffset::Gap { .. } => {
                if let Ok(ts) = amb.compatible() {
                    let resolved_ms = ts.as_millisecond();
                    if resolved_ms > after_ms {
                        return Some(resolved_ms);
                    }
                }
            }
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Standard 5-Field Cron Expression Parser & DST-Safe Stepper
// ---------------------------------------------------------------------------

/// Result of resolving one cron occurrence against an IANA timezone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CronOccurrence {
    /// Resolved UTC timestamp in milliseconds.
    pub ms: i64,
    /// Optional DST disambiguation note (`"dst_gap_shifted"` or `"dst_fold_first"`).
    pub dst_note: Option<String>,
}

/// Parsed standard 5-field cron schedule (`min hour dom month dow`) with Vixie DOM/DOW semantics.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CronExpr {
    raw: String,
    minutes: u64,
    hours: u32,
    doms: u32,
    dom_wildcard: bool,
    months: u16,
    dows: u8,
    dow_wildcard: bool,
}

impl CronExpr {
    /// Parses a standard 5-field cron expression or `@hourly`/`@daily`/`@weekly`/`@monthly` alias.
    pub fn parse(expr: &str) -> Result<Self> {
        let trimmed = expr.trim();
        let expanded = match trimmed.to_ascii_lowercase().as_str() {
            "@hourly" => "0 * * * *",
            "@daily" | "@midnight" => "0 0 * * *",
            "@weekly" => "0 0 * * 0",
            "@monthly" => "0 0 1 * *",
            _ => trimmed,
        };
        let parts: Vec<&str> = expanded.split_whitespace().collect();
        if parts.len() != 5 {
            return Err(SchedulerError::InvalidArgument(format!(
                "invalid 5-field cron expression '{expr}' (expected '<min> <hour> <dom> <month> <dow>', got {} fields)",
                parts.len()
            )));
        }

        let (minutes, _) = parse_cron_field(parts[0], 0, 59, CronFieldKind::Numeric)?;
        let (hours, _) = parse_cron_field(parts[1], 0, 23, CronFieldKind::Numeric)?;
        let (doms, day_of_month_any) = parse_cron_field(parts[2], 1, 31, CronFieldKind::Numeric)?;
        let (months, _) = parse_cron_field(parts[3], 1, 12, CronFieldKind::Month)?;
        let (dows_raw, weekday_any) = parse_cron_field(parts[4], 0, 7, CronFieldKind::Dow)?;

        // Normalize Sunday = 7 into bit 0.
        let mut dows_mask = dows_raw & 0x7f;
        if (dows_raw & (1u64 << 7)) != 0 {
            dows_mask |= 1u64;
        }

        #[allow(clippy::cast_possible_truncation)]
        Ok(Self {
            raw: trimmed.to_owned(),
            minutes,
            hours: hours as u32,
            doms: doms as u32,
            dom_wildcard: day_of_month_any,
            months: months as u16,
            dows: dows_mask as u8,
            dow_wildcard: weekday_any,
        })
    }

    /// Returns the original expression text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.raw
    }

    /// Computes the earliest occurrence strictly after `after_ms` in `tz`, using calendar stepping
    /// and explicit `jiff` DST disambiguation.
    pub fn next_after(&self, after_ms: i64, tz: &TimeZone) -> Result<CronOccurrence> {
        let base_ts = Timestamp::from_millisecond(after_ms).map_err(|err| {
            SchedulerError::InvalidArgument(format!("timestamp out of range ({after_ms}): {err}"))
        })?;
        let zoned = base_ts.to_zoned_datetime(tz.clone());
        let start_civil = zoned.datetime();

        // Advance to the next whole civil minute strictly past `start_civil` so DST fall-back folds
        // never re-trigger the exact same civil wall-clock minute twice.
        let (mut date, mut hour, mut minute) = advance_one_minute(start_civil)?;
        let max_year = start_civil
            .date()
            .year()
            .saturating_add(MAX_CRON_SEARCH_YEARS);

        while date.year() <= max_year {
            if !self.matches_month(date.month()) {
                date = next_month_first(date)?;
                hour = 0;
                minute = 0;
                continue;
            }
            if !self.matches_day(date) {
                date = date.tomorrow().map_err(|err| {
                    SchedulerError::InvalidArgument(format!("cron date overflow: {err}"))
                })?;
                hour = 0;
                minute = 0;
                continue;
            }
            let Some(next_h) = self.next_hour(hour) else {
                date = date.tomorrow().map_err(|err| {
                    SchedulerError::InvalidArgument(format!("cron date overflow: {err}"))
                })?;
                hour = 0;
                minute = 0;
                continue;
            };
            if next_h != hour {
                hour = next_h;
                minute = 0;
            }
            let Some(next_m) = self.next_minute(minute) else {
                if hour == 23 {
                    date = date.tomorrow().map_err(|err| {
                        SchedulerError::InvalidArgument(format!("cron date overflow: {err}"))
                    })?;
                    hour = 0;
                } else {
                    hour += 1;
                }
                minute = 0;
                continue;
            };
            minute = next_m;

            let civil = DateTime::from_parts(date, Time::constant(hour, minute, 0, 0));
            let amb = tz.to_ambiguous_zoned_datetime(civil);
            let dst_note = match amb.offset() {
                AmbiguousOffset::Unambiguous { .. } => None,
                AmbiguousOffset::Gap { .. } => Some("dst_gap_shifted".to_owned()),
                AmbiguousOffset::Fold { .. } => Some("dst_fold_first".to_owned()),
            };
            let resolved = amb.compatible().map_err(|err| {
                SchedulerError::InvalidArgument(format!("DST resolution failed: {err}"))
            })?;
            let resolved_ms = resolved.timestamp().as_millisecond();
            if resolved_ms > after_ms {
                return Ok(CronOccurrence {
                    ms: resolved_ms,
                    dst_note,
                });
            }

            // Edge case: civil minute shifted earlier or equal due to weird tz transition; step +1m.
            let next_step = advance_one_minute(civil)?;
            date = next_step.0;
            hour = next_step.1;
            minute = next_step.2;
        }

        Err(SchedulerError::InvalidArgument(format!(
            "cron expression '{}' produces no occurrence within {MAX_CRON_SEARCH_YEARS} years",
            self.raw
        )))
    }

    fn matches_month(&self, month: i8) -> bool {
        let bit = u16::try_from(month).ok().filter(|m| (1..=12).contains(m));
        bit.is_some_and(|m| (self.months & (1u16 << m)) != 0)
    }

    fn matches_day(&self, date: Date) -> bool {
        let day_of_month_match =
            u32::try_from(date.day()).is_ok_and(|d| (self.doms & (1u32 << d)) != 0);
        let dow_idx = weekday_to_cron_dow(date.weekday());
        let weekday_match = (self.dows & (1u8 << dow_idx)) != 0;
        match (self.dom_wildcard, self.dow_wildcard) {
            (true, true) => true,
            (true, false) => weekday_match,
            (false, true) => day_of_month_match,
            // Standard Vixie cron: when both DOM and DOW are restricted, either matching suffices.
            (false, false) => day_of_month_match || weekday_match,
        }
    }

    fn next_hour(&self, from: i8) -> Option<i8> {
        for h in from..=23 {
            if let Ok(bit) = u32::try_from(h)
                && (self.hours & (1u32 << bit)) != 0
            {
                return Some(h);
            }
        }
        None
    }

    fn next_minute(&self, from: i8) -> Option<i8> {
        for m in from..=59 {
            if let Ok(bit) = u32::try_from(m)
                && (self.minutes & (1u64 << bit)) != 0
            {
                return Some(m);
            }
        }
        None
    }
}

/// Normalizes and validates a caller [`TriggerInput`] into a canonical [`TriggerSpec`], also
/// computing its initial `next_fire_at_ms` relative to `now_ms`.
#[allow(clippy::too_many_lines)]
pub fn normalize_trigger(
    input: &TriggerInput,
    now_ms: i64,
    cfg: &SchedulerRuntimeConfig,
) -> Result<(TriggerSpec, Option<i64>)> {
    let (default_tz, default_tz_name) =
        resolve_effective_timezone(cfg.default_timezone.as_deref())?;

    match input {
        TriggerInput::At { at, after_secs } => {
            let at_ms = match (at.as_deref(), after_secs) {
                (Some(raw), None) => parse_rfc3339_ms(raw)?,
                (None, Some(secs)) => {
                    if *secs == 0 {
                        return Err(SchedulerError::InvalidArgument(
                            "trigger.after_secs must be >= 1".to_owned(),
                        ));
                    }
                    let delta_ms = i64::try_from(*secs)
                        .ok()
                        .and_then(|s| s.checked_mul(1_000))
                        .ok_or_else(|| {
                            SchedulerError::InvalidArgument(
                                "trigger.after_secs overflow".to_owned(),
                            )
                        })?;
                    now_ms.saturating_add(delta_ms)
                }
                (Some(_), Some(_)) => {
                    return Err(SchedulerError::InvalidArgument(
                        "trigger 'at' must specify either 'at' or 'after_secs', not both"
                            .to_owned(),
                    ));
                }
                (None, None) => {
                    return Err(SchedulerError::InvalidArgument(
                        "trigger 'at' requires either 'at' (RFC 3339) or 'after_secs'".to_owned(),
                    ));
                }
            };
            if at_ms < now_ms.saturating_sub(AT_PAST_TOLERANCE_MS) {
                return Err(SchedulerError::InvalidArgument(
                    "trigger 'at' timestamp is in the past".to_owned(),
                ));
            }
            Ok((TriggerSpec::At { at_ms }, Some(at_ms)))
        }
        TriggerInput::Cron { expr, tz } => {
            let parsed = CronExpr::parse(expr)?;
            let (zone, canonical_tz) = match tz.as_deref().map(str::trim).filter(|s| !s.is_empty())
            {
                Some(raw_tz) => {
                    let z = parse_timezone(raw_tz)?;
                    let name = z.iana_name().unwrap_or(raw_tz).to_owned();
                    (z, name)
                }
                None => (default_tz, default_tz_name),
            };
            let occ = parsed.next_after(now_ms, &zone)?;
            Ok((
                TriggerSpec::Cron {
                    expr: parsed.as_str().to_owned(),
                    tz: canonical_tz,
                },
                Some(occ.ms),
            ))
        }
        TriggerInput::Every {
            interval_secs,
            jitter_secs,
        } => {
            if *interval_secs < cfg.min_interval_secs {
                return Err(SchedulerError::InvalidArgument(format!(
                    "trigger.interval_secs ({interval_secs}) must be >= config.min_interval_secs ({})",
                    cfg.min_interval_secs
                )));
            }
            if let Some(jitter) = jitter_secs
                && *jitter > *interval_secs / 2
            {
                return Err(SchedulerError::InvalidArgument(format!(
                    "trigger.jitter_secs ({jitter}) must be <= interval_secs / 2 ({})",
                    *interval_secs / 2
                )));
            }
            let delta_ms = i64::try_from(*interval_secs)
                .ok()
                .and_then(|s| s.checked_mul(1_000))
                .ok_or_else(|| {
                    SchedulerError::InvalidArgument("trigger.interval_secs overflow".to_owned())
                })?;
            let next_ms = now_ms.saturating_add(delta_ms);
            Ok((
                TriggerSpec::Every {
                    interval_secs: *interval_secs,
                    jitter_secs: *jitter_secs,
                },
                Some(next_ms),
            ))
        }
        TriggerInput::Idle {
            idle_secs,
            cooldown_secs,
        } => {
            if *idle_secs < cfg.min_interval_secs {
                return Err(SchedulerError::InvalidArgument(format!(
                    "trigger.idle_secs ({idle_secs}) must be >= config.min_interval_secs ({})",
                    cfg.min_interval_secs
                )));
            }
            let cooldown = cooldown_secs.unwrap_or(DEFAULT_IDLE_COOLDOWN_SECS);
            Ok((
                TriggerSpec::Idle {
                    idle_secs: *idle_secs,
                    cooldown_secs: cooldown,
                },
                None,
            ))
        }
        TriggerInput::Signal {
            pattern,
            payload_match,
            one_shot,
            timeout_secs,
            timeout_at,
            cooldown_secs,
        } => {
            let clean_pattern = validate_signal_trigger_pattern(pattern)?;
            if *one_shot {
                if cooldown_secs.is_some() {
                    return Err(SchedulerError::InvalidArgument(
                        "trigger.cooldown_secs is only allowed on recurring signal triggers (one_shot = false)"
                            .to_owned(),
                    ));
                }
                let timeout_at_ms = match (timeout_at.as_deref(), timeout_secs) {
                    (Some(_), Some(_)) => {
                        return Err(SchedulerError::InvalidArgument(
                            "specify at most one of 'timeout_secs' or 'timeout_at'".to_owned(),
                        ));
                    }
                    (Some(raw), None) => {
                        let ms = parse_rfc3339_ms(raw)?;
                        if ms < now_ms.saturating_sub(AT_PAST_TOLERANCE_MS) {
                            return Err(SchedulerError::InvalidArgument(
                                "trigger.timeout_at is in the past".to_owned(),
                            ));
                        }
                        Some(ms)
                    }
                    (None, Some(secs)) => {
                        if *secs == 0 {
                            return Err(SchedulerError::InvalidArgument(
                                "trigger.timeout_secs must be >= 1".to_owned(),
                            ));
                        }
                        let delta_ms = i64::try_from(*secs)
                            .ok()
                            .and_then(|s| s.checked_mul(1_000))
                            .ok_or_else(|| {
                                SchedulerError::InvalidArgument(
                                    "trigger.timeout_secs overflow".to_owned(),
                                )
                            })?;
                        Some(now_ms.saturating_add(delta_ms))
                    }
                    (None, None) => None,
                };
                Ok((
                    TriggerSpec::Signal {
                        pattern: clean_pattern,
                        payload_match: payload_match.clone(),
                        one_shot: true,
                        timeout_at_ms,
                        cooldown_secs: None,
                    },
                    timeout_at_ms,
                ))
            } else {
                if timeout_secs.is_some() || timeout_at.is_some() {
                    return Err(SchedulerError::InvalidArgument(
                        "timeout_secs / timeout_at is only allowed on one-shot signal triggers (one_shot = true)"
                            .to_owned(),
                    ));
                }
                let cooldown = cooldown_secs.unwrap_or(DEFAULT_SIGNAL_COOLDOWN_SECS);
                Ok((
                    TriggerSpec::Signal {
                        pattern: clean_pattern,
                        payload_match: payload_match.clone(),
                        one_shot: false,
                        timeout_at_ms: None,
                        cooldown_secs: Some(cooldown),
                    },
                    None,
                ))
            }
        }
    }
}

/// Computes the next scheduled UTC fire timestamp strictly after `after_ms` for a recurring
/// [`TriggerSpec`], returning `Ok(None)` for one-shot or event-only triggers.
pub fn compute_next_fire_ms(
    trigger: &TriggerSpec,
    after_ms: i64,
    jitter_draw_secs: Option<u64>,
) -> Result<Option<(i64, Option<String>)>> {
    match trigger {
        TriggerSpec::At { .. } | TriggerSpec::Idle { .. } | TriggerSpec::Signal { .. } => Ok(None),
        TriggerSpec::Cron { expr, tz } => {
            let zone = parse_timezone(tz)?;
            let parsed = CronExpr::parse(expr)?;
            let occ = parsed.next_after(after_ms, &zone)?;
            Ok(Some((occ.ms, occ.dst_note)))
        }
        TriggerSpec::Every {
            interval_secs,
            jitter_secs,
        } => {
            let jitter = match (jitter_secs, jitter_draw_secs) {
                (Some(max_j), Some(draw)) if *max_j > 0 => draw % (*max_j + 1),
                _ => 0,
            };
            let total_secs = interval_secs.saturating_add(jitter);
            let delta_ms = i64::try_from(total_secs)
                .ok()
                .and_then(|s| s.checked_mul(1_000))
                .ok_or_else(|| SchedulerError::InvalidArgument("interval overflow".to_owned()))?;
            Ok(Some((after_ms.saturating_add(delta_ms), None)))
        }
    }
}

/// Computes a concise human-readable description of a normalized [`TriggerSpec`].
#[must_use]
pub fn describe_trigger(trigger: &TriggerSpec, display_tz: &TimeZone) -> String {
    match trigger {
        TriggerSpec::At { at_ms } => {
            format!("once at {}", format_rfc3339_in_tz(*at_ms, display_tz))
        }
        TriggerSpec::Cron { expr, tz } => format!("cron '{expr}' ({tz})"),
        TriggerSpec::Every {
            interval_secs,
            jitter_secs,
        } => match jitter_secs {
            Some(j) if *j > 0 => format!(
                "every {} (jitter <= {})",
                format_duration_compact(*interval_secs),
                format_duration_compact(*j)
            ),
            _ => format!("every {}", format_duration_compact(*interval_secs)),
        },
        TriggerSpec::Idle {
            idle_secs,
            cooldown_secs,
        } => format!(
            "when Foreground idle >= {} (cooldown {})",
            format_duration_compact(*idle_secs),
            format_duration_compact(*cooldown_secs)
        ),
        TriggerSpec::Signal {
            pattern,
            one_shot,
            timeout_at_ms,
            cooldown_secs,
            ..
        } => {
            if *one_shot {
                match timeout_at_ms {
                    Some(ts) => format!(
                        "on signal '{pattern}' or timeout at {}",
                        format_rfc3339_in_tz(*ts, display_tz)
                    ),
                    None => format!("on signal '{pattern}' (one-shot)"),
                }
            } else {
                format!(
                    "on signal '{pattern}' (recurring, cooldown {})",
                    format_duration_compact(cooldown_secs.unwrap_or(DEFAULT_SIGNAL_COOLDOWN_SECS))
                )
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
enum CronFieldKind {
    Numeric,
    Month,
    Dow,
}

fn parse_cron_field(raw: &str, min: u8, max: u8, kind: CronFieldKind) -> Result<(u64, bool)> {
    let trimmed = raw.trim();
    if trimmed == "*" {
        let mut mask = 0u64;
        for v in min..=max {
            mask |= 1u64 << v;
        }
        return Ok((mask, true));
    }

    let mut mask = 0u64;
    for part in trimmed.split(',') {
        let token = part.trim();
        if token.is_empty() {
            return Err(SchedulerError::InvalidArgument(format!(
                "empty cron token in '{raw}'"
            )));
        }
        let (range_part, step) = match token.split_once('/') {
            Some((lhs, rhs)) => {
                let s = rhs.parse::<u8>().map_err(|_| {
                    SchedulerError::InvalidArgument(format!("invalid cron step '{rhs}' in '{raw}'"))
                })?;
                if s == 0 {
                    return Err(SchedulerError::InvalidArgument(format!(
                        "cron step must be >= 1 in '{raw}'"
                    )));
                }
                (lhs, s)
            }
            None => (token, 1),
        };

        let (start, end) = if range_part == "*" {
            (min, max)
        } else if let Some((a, b)) = range_part.split_once('-') {
            let start = parse_cron_atom(a, min, max, kind)?;
            let end = parse_cron_atom(b, min, max, kind)?;
            if start > end {
                return Err(SchedulerError::InvalidArgument(format!(
                    "descending cron range '{range_part}' in '{raw}'"
                )));
            }
            (start, end)
        } else {
            let single = parse_cron_atom(range_part, min, max, kind)?;
            if token.contains('/') {
                (single, max)
            } else {
                (single, single)
            }
        };

        let mut v = start;
        while v <= end {
            mask |= 1u64 << v;
            match v.checked_add(step) {
                Some(next) => v = next,
                None => break,
            }
        }
    }

    if mask == 0 {
        return Err(SchedulerError::InvalidArgument(format!(
            "empty cron field '{raw}'"
        )));
    }
    Ok((mask, false))
}

fn parse_cron_atom(raw: &str, min: u8, max: u8, kind: CronFieldKind) -> Result<u8> {
    let upper = raw.trim().to_ascii_uppercase();
    let parsed = match kind {
        CronFieldKind::Month => match upper.as_str() {
            "JAN" => Some(1),
            "FEB" => Some(2),
            "MAR" => Some(3),
            "APR" => Some(4),
            "MAY" => Some(5),
            "JUN" => Some(6),
            "JUL" => Some(7),
            "AUG" => Some(8),
            "SEP" => Some(9),
            "OCT" => Some(10),
            "NOV" => Some(11),
            "DEC" => Some(12),
            _ => upper.parse::<u8>().ok(),
        },
        CronFieldKind::Dow => match upper.as_str() {
            "SUN" => Some(0),
            "MON" => Some(1),
            "TUE" => Some(2),
            "WED" => Some(3),
            "THU" => Some(4),
            "FRI" => Some(5),
            "SAT" => Some(6),
            _ => upper.parse::<u8>().ok(),
        },
        CronFieldKind::Numeric => upper.parse::<u8>().ok(),
    };
    let val = parsed
        .ok_or_else(|| SchedulerError::InvalidArgument(format!("invalid cron value '{raw}'")))?;
    if val < min || val > max {
        return Err(SchedulerError::InvalidArgument(format!(
            "cron value '{raw}' out of bounds ({min}..={max})"
        )));
    }
    Ok(val)
}

fn advance_one_minute(dt: DateTime) -> Result<(Date, i8, i8)> {
    let mut date = dt.date();
    let mut hour = dt.time().hour();
    let mut minute = dt.time().minute() + 1;
    if minute >= 60 {
        minute = 0;
        hour += 1;
        if hour >= 24 {
            hour = 0;
            date = date.tomorrow().map_err(|err| {
                SchedulerError::InvalidArgument(format!("date overflow stepping minute: {err}"))
            })?;
        }
    }
    Ok((date, hour, minute))
}

fn next_month_first(date: Date) -> Result<Date> {
    let (year, month) = if date.month() == 12 {
        (date.year().saturating_add(1), 1)
    } else {
        (date.year(), date.month() + 1)
    };
    Date::new(year, month, 1).map_err(|err| {
        SchedulerError::InvalidArgument(format!("date overflow stepping month: {err}"))
    })
}

const fn short_weekday(day: Weekday) -> &'static str {
    match day {
        Weekday::Monday => "Mon",
        Weekday::Tuesday => "Tue",
        Weekday::Wednesday => "Wed",
        Weekday::Thursday => "Thu",
        Weekday::Friday => "Fri",
        Weekday::Saturday => "Sat",
        Weekday::Sunday => "Sun",
    }
}

const fn weekday_to_cron_dow(day: Weekday) -> u8 {
    match day {
        Weekday::Sunday => 0,
        Weekday::Monday => 1,
        Weekday::Tuesday => 2,
        Weekday::Wednesday => 3,
        Weekday::Thursday => 4,
        Weekday::Friday => 5,
        Weekday::Saturday => 6,
    }
}
