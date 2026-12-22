// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Eligibility depends on this registration, never the source-wide WebSocket count.

use crate::contract::{Destination, MAX_FOLLOWED_BOTS, Preferences, QuietHours};
use jiff::{Timestamp, tz::TimeZone};
use proto::SourceId;
use std::collections::HashSet;

pub fn valid_preferences(prefs: &Preferences) -> bool {
    if prefs.followed_bots.len() > MAX_FOLLOWED_BOTS
        || prefs.followed_bots.iter().collect::<HashSet<_>>().len() != prefs.followed_bots.len()
    {
        return false;
    }
    prefs.quiet_hours.as_ref().is_none_or(|hours| {
        hours.start_minute < 1440
            && hours.end_minute < 1440
            && hours.start_minute != hours.end_minute
            && (1..=80).contains(&hours.time_zone.len())
            && TimeZone::get(&hours.time_zone).is_ok()
    })
}

pub fn quiet_at(hours: &QuietHours, now_ms: i64) -> bool {
    let (Ok(zone), Ok(timestamp)) = (
        TimeZone::get(&hours.time_zone),
        Timestamp::from_millisecond(now_ms),
    ) else {
        return true;
    };
    let time = timestamp.to_zoned_datetime(zone).time();
    let minute = i16::from(time.hour()) * 60 + i16::from(time.minute());
    let Ok(minute) = u16::try_from(minute) else {
        return true;
    };
    if hours.start_minute < hours.end_minute {
        (hours.start_minute..hours.end_minute).contains(&minute)
    } else {
        minute >= hours.start_minute || minute < hours.end_minute
    }
}

pub fn follows(prefs: &Preferences, destination: &Destination) -> bool {
    match destination {
        Destination::Reply { .. } => prefs.replies,
        Destination::Bot { bot_id } => prefs.followed_bots.contains(bot_id),
    }
}

pub struct Audience<'a> {
    pub source: &'a SourceId,
    pub preferences: &'a Preferences,
    pub foreground_until_ms: i64,
}

impl Audience<'_> {
    pub fn eligible(
        &self,
        channel: Option<&SourceId>,
        destination: &Destination,
        now_ms: i64,
    ) -> bool {
        let authorized = match destination {
            Destination::Reply { .. } => channel == Some(self.source),
            Destination::Bot { .. } => channel.is_none(),
        };
        authorized
            && now_ms >= self.foreground_until_ms
            && follows(self.preferences, destination)
            && !self
                .preferences
                .quiet_hours
                .as_ref()
                .is_some_and(|hours| quiet_at(hours, now_ms))
    }
}
