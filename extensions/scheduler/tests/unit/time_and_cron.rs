// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Unit tests for `jiff` 5-field cron stepping, DST spring-forward/fall-back disambiguation,
//! cross-midnight quiet-hours deferral, duration parsing, and trigger normalization.

use std::error::Error;

use om_ext_scheduler::{
    CronExpr, QuietPolicy, QuietWindow, SchedulerRuntimeConfig, TriggerInput, TriggerSpec,
    apply_quiet_deferral, compute_next_fire_ms, defer_out_of_quiet_hours, format_rfc3339_in_tz,
    is_in_quiet_hours, next_quiet_boundary_ms, normalize_trigger, parse_duration_secs,
    parse_rfc3339_ms, parse_timezone,
};

type TestResult = Result<(), Box<dyn Error>>;

#[test]
fn cron_parses_standard_and_aliases_and_rejects_invalid() {
    assert!(CronExpr::parse("0 9 * * 1-5").is_ok());
    assert!(CronExpr::parse("*/15 8-18 1,15 jan-dec mon,wed,fri").is_ok());
    assert!(CronExpr::parse("@hourly").is_ok());
    assert!(CronExpr::parse("@daily").is_ok());
    assert!(CronExpr::parse("@weekly").is_ok());
    assert!(CronExpr::parse("@monthly").is_ok());
    assert!(CronExpr::parse("0 9 * * 7").is_ok()); // Sunday = 7

    assert!(CronExpr::parse("0 9 * *").is_err()); // 4 fields
    assert!(CronExpr::parse("0 9 * * * *").is_err()); // 6 fields
    assert!(CronExpr::parse("60 9 * * *").is_err()); // minute out of range
    assert!(CronExpr::parse("0 24 * * *").is_err()); // hour out of range
    assert!(CronExpr::parse("*/0 * * * *").is_err()); // step 0
    assert!(CronExpr::parse("0 9 32 * *").is_err()); // dom out of range
}

#[test]
fn cron_handles_feb_29_leap_year_stepping() -> TestResult {
    let tz = parse_timezone("UTC")?;
    let cron = CronExpr::parse("0 9 29 2 *")?;
    let after = parse_rfc3339_ms("2025-01-01T00:00:00Z")?;
    let occ = cron.next_after(after, &tz)?;
    assert_eq!(
        format_rfc3339_in_tz(occ.ms, &tz),
        "2028-02-29T09:00:00+00:00"
    );
    Ok(())
}

#[test]
fn cron_handles_dst_spring_forward_gap_and_fall_back_fold_without_double_fire() -> TestResult {
    let ny = parse_timezone("America/New_York")?;

    // Spring-forward gap: 2026-03-08 02:30 does not exist in America/New_York (clocks jump 02:00 -> 03:00 EDT).
    let gap_cron = CronExpr::parse("30 2 8 3 *")?;
    let before_gap = parse_rfc3339_ms("2026-03-08T01:00:00-05:00")?;
    let gap_occ = gap_cron.next_after(before_gap, &ny)?;
    assert_eq!(gap_occ.dst_note.as_deref(), Some("dst_gap_shifted"));
    assert_eq!(
        format_rfc3339_in_tz(gap_occ.ms, &ny),
        "2026-03-08T03:30:00-04:00"
    );

    // Fall-back fold: 2026-11-01 01:30 occurs twice (01:30-04:00 EDT and 01:30-05:00 EST).
    // Stepping must fire ONCE on the first occurrence (-04:00) and then advance to the next day!
    let fold_cron = CronExpr::parse("30 1 * * *")?;
    let before_fold = parse_rfc3339_ms("2026-11-01T00:00:00-04:00")?;
    let first = fold_cron.next_after(before_fold, &ny)?;
    assert_eq!(first.dst_note.as_deref(), Some("dst_fold_first"));
    assert_eq!(
        format_rfc3339_in_tz(first.ms, &ny),
        "2026-11-01T01:30:00-04:00"
    );

    let second = fold_cron.next_after(first.ms, &ny)?;
    assert_eq!(
        format_rfc3339_in_tz(second.ms, &ny),
        "2026-11-02T01:30:00-05:00"
    );
    Ok(())
}

#[test]
fn quiet_hours_cross_midnight_and_daytime_deferral_are_exact() -> TestResult {
    let sh = parse_timezone("Asia/Shanghai")?;
    let cross = QuietWindow::from_hh_mm("23:00", "08:00")?;

    // 23:30 -> deferred to next morning 08:00
    let late = parse_rfc3339_ms("2026-12-08T23:30:00+08:00")?;
    assert!(is_in_quiet_hours(late, &sh, cross));
    let (eff, deferred) = defer_out_of_quiet_hours(late, &sh, cross);
    assert!(deferred);
    assert_eq!(format_rfc3339_in_tz(eff, &sh), "2026-12-09T08:00:00+08:00");

    // 03:15 -> deferred to same morning 08:00
    let early = parse_rfc3339_ms("2026-12-09T03:15:00+08:00")?;
    assert!(is_in_quiet_hours(early, &sh, cross));
    let (eff2, deferred2) = defer_out_of_quiet_hours(early, &sh, cross);
    assert!(deferred2);
    assert_eq!(format_rfc3339_in_tz(eff2, &sh), "2026-12-09T08:00:00+08:00");

    // 08:00 exact boundary -> NOT inside quiet hours
    let boundary = parse_rfc3339_ms("2026-12-09T08:00:00+08:00")?;
    assert!(!is_in_quiet_hours(boundary, &sh, cross));

    // Only QuietPolicy::Defer shifts time; RunSilent / Bypass / None never shift.
    let cfg = SchedulerRuntimeConfig {
        default_timezone: Some("Asia/Shanghai".to_owned()),
        quiet_hours_enabled: true,
        quiet_hours_start: "23:00".to_owned(),
        quiet_hours_end: "08:00".to_owned(),
        ..SchedulerRuntimeConfig::default()
    };
    assert!(apply_quiet_deferral(late, &sh, &cfg, Some(QuietPolicy::Defer)).1);
    assert!(!apply_quiet_deferral(late, &sh, &cfg, Some(QuietPolicy::RunSilent)).1);
    assert!(!apply_quiet_deferral(late, &sh, &cfg, Some(QuietPolicy::Bypass)).1);
    assert!(!apply_quiet_deferral(late, &sh, &cfg, None).1);
    Ok(())
}

#[test]
fn quiet_hours_dst_fall_back_repeated_hour_resolves_earlier_and_later() -> TestResult {
    let ny = parse_timezone("America/New_York")?;

    // On 2026-11-01 in America/New_York, 01:00..02:00 repeats (-04:00 EDT then -05:00 EST).
    let ending_in_fold = QuietWindow::from_hh_mm("23:00", "01:30")?;

    // First 01:15 (-04:00 EDT) defers to first 01:30 (-04:00 EDT).
    let first_0115 = parse_rfc3339_ms("2026-11-01T01:15:00-04:00")?;
    let (eff1, deferred1) = defer_out_of_quiet_hours(first_0115, &ny, ending_in_fold);
    assert!(deferred1);
    assert_eq!(format_rfc3339_in_tz(eff1, &ny), "2026-11-01T01:30:00-04:00");
    let next1 = next_quiet_boundary_ms(first_0115, &ny, ending_in_fold)
        .ok_or("expected next quiet boundary for first 01:15")?;
    assert_eq!(
        format_rfc3339_in_tz(next1, &ny),
        "2026-11-01T01:30:00-04:00"
    );

    // Second 01:15 (-05:00 EST, after fall-back) must defer to second 01:30 (-05:00 EST), NOT
    // resolve to the past -04:00 occurrence!
    let second_0115 = parse_rfc3339_ms("2026-11-01T01:15:00-05:00")?;
    let (eff2, deferred2) = defer_out_of_quiet_hours(second_0115, &ny, ending_in_fold);
    assert!(
        deferred2 && eff2 > second_0115,
        "second 01:15 EST must defer forward out of quiet hours"
    );
    assert_eq!(format_rfc3339_in_tz(eff2, &ny), "2026-11-01T01:30:00-05:00");
    let next2 = next_quiet_boundary_ms(second_0115, &ny, ending_in_fold)
        .ok_or("expected next quiet boundary for second 01:15")?;
    assert!(next2 > second_0115);
    assert_eq!(
        format_rfc3339_in_tz(next2, &ny),
        "2026-11-01T01:30:00-05:00"
    );

    // Quiet window starting inside the fold (01:30-08:00): at second 01:15 EST (inactive),
    // the next quiet boundary must be second 01:30 EST (+15m), not first 01:30 EDT (-45m).
    let starting_in_fold = QuietWindow::from_hh_mm("01:30", "08:00")?;
    let next_start = next_quiet_boundary_ms(second_0115, &ny, starting_in_fold)
        .ok_or("expected next quiet start boundary for second 01:15")?;
    assert!(next_start > second_0115);
    assert_eq!(
        format_rfc3339_in_tz(next_start, &ny),
        "2026-11-01T01:30:00-05:00"
    );
    Ok(())
}

#[test]
fn duration_parser_handles_compound_and_rejects_invalid() -> TestResult {
    assert_eq!(parse_duration_secs("30s")?, 30);
    assert_eq!(parse_duration_secs("5m")?, 300);
    assert_eq!(parse_duration_secs("1h30m")?, 5_400);
    assert_eq!(parse_duration_secs("2d")?, 172_800);
    assert_eq!(parse_duration_secs("1w")?, 604_800);
    assert_eq!(parse_duration_secs("120")?, 120);
    assert!(parse_duration_secs("").is_err());
    assert!(parse_duration_secs("10x").is_err());
    Ok(())
}

#[test]
fn time_trigger_normalization_enforces_invariants() -> TestResult {
    let now = parse_rfc3339_ms("2026-12-08T10:00:00Z")?;
    let cfg = SchedulerRuntimeConfig {
        default_timezone: Some("UTC".to_owned()),
        min_interval_secs: 60,
        ..SchedulerRuntimeConfig::default()
    };

    // Mutually exclusive at / after_secs
    assert!(
        normalize_trigger(
            &TriggerInput::At {
                at: Some("2026-12-08T11:00:00Z".to_owned()),
                after_secs: Some(60),
            },
            now,
            &cfg
        )
        .is_err()
    );
    // Past `at` rejected
    assert!(
        normalize_trigger(
            &TriggerInput::At {
                at: Some("2026-12-08T09:00:00Z".to_owned()),
                after_secs: None,
            },
            now,
            &cfg
        )
        .is_err()
    );
    // Interval below min_interval_secs rejected
    assert!(
        normalize_trigger(
            &TriggerInput::Every {
                interval_secs: 30,
                jitter_secs: None,
            },
            now,
            &cfg
        )
        .is_err()
    );
    // Jitter > interval/2 rejected
    assert!(
        normalize_trigger(
            &TriggerInput::Every {
                interval_secs: 120,
                jitter_secs: Some(61),
            },
            now,
            &cfg
        )
        .is_err()
    );

    // Valid recurring interval stepping respects bounded jitter
    let (spec, _) = normalize_trigger(
        &TriggerInput::Every {
            interval_secs: 120,
            jitter_secs: Some(30),
        },
        now,
        &cfg,
    )?;
    assert!(matches!(spec, TriggerSpec::Every { .. }));
    let (next_ms, _) = compute_next_fire_ms(&spec, now, Some(999))?
        .ok_or("expected next fire timestamp for recurring trigger")?;
    assert!(next_ms >= now + 120_000 && next_ms <= now + 150_000);
    Ok(())
}

#[test]
fn signal_trigger_normalization_enforces_invariants() -> TestResult {
    let now = parse_rfc3339_ms("2026-12-08T10:00:00Z")?;
    let cfg = SchedulerRuntimeConfig {
        default_timezone: Some("UTC".to_owned()),
        min_interval_secs: 60,
        ..SchedulerRuntimeConfig::default()
    };

    // Signal pattern starting with `scheduler.` rejected
    assert!(
        normalize_trigger(
            &TriggerInput::Signal {
                pattern: "scheduler.run.fired".to_owned(),
                payload_match: None,
                one_shot: true,
                timeout_secs: Some(60),
                timeout_at: None,
                cooldown_secs: None,
            },
            now,
            &cfg
        )
        .is_err()
    );
    // One-shot signal cannot set cooldown_secs; recurring signal cannot set timeout_secs
    assert!(
        normalize_trigger(
            &TriggerInput::Signal {
                pattern: "ci.build.finished".to_owned(),
                payload_match: None,
                one_shot: true,
                timeout_secs: Some(60),
                timeout_at: None,
                cooldown_secs: Some(10),
            },
            now,
            &cfg
        )
        .is_err()
    );
    assert!(
        normalize_trigger(
            &TriggerInput::Signal {
                pattern: "ci.build.finished".to_owned(),
                payload_match: None,
                one_shot: false,
                timeout_secs: Some(60),
                timeout_at: None,
                cooldown_secs: Some(10),
            },
            now,
            &cfg
        )
        .is_err()
    );
    Ok(())
}
