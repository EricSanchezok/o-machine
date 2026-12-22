// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use om_ext_push::{
    contract::{Destination, Preferences, QuietHours},
    policy::{Audience, quiet_at, valid_preferences},
};
use proto::{BotId, SourceId};

#[test]
fn one_source_can_have_independent_phones_and_expiring_presence()
-> Result<(), Box<dyn std::error::Error>> {
    let source = SourceId::new("phone")?;
    let other = SourceId::new("other")?;
    let bot_id = BotId::new("draft")?;
    let prefs = Preferences {
        followed_bots: vec![bot_id.clone()],
        ..Preferences::default()
    };
    let foreground = Audience {
        source: &source,
        preferences: &prefs,
        foreground_until_ms: 1000,
    };
    let background = Audience {
        source: &source,
        preferences: &prefs,
        foreground_until_ms: 0,
    };
    let reply = Destination::Reply { event_id: 1 };
    assert!(!foreground.eligible(Some(&source), &reply, 990));
    assert!(background.eligible(Some(&source), &reply, 990));
    assert!(foreground.eligible(Some(&source), &reply, 1000));
    assert!(!background.eligible(Some(&other), &reply, 990));
    assert!(!background.eligible(None, &reply, 990));
    assert!(background.eligible(None, &Destination::Bot { bot_id }, 990));
    assert!(!background.eligible(
        None,
        &Destination::Bot {
            bot_id: BotId::new("other")?
        },
        990
    ));
    Ok(())
}

#[test]
fn quiet_hours_cover_midnight_half_open_end_and_both_occurrences_of_dst_hour() {
    let mut quiet = QuietHours {
        time_zone: "Asia/Shanghai".into(),
        start_minute: 22 * 60,
        end_minute: 8 * 60,
    };
    assert!(quiet_at(&quiet, -1));
    assert!(!quiet_at(&quiet, 0));
    assert!(quiet_at(&quiet, 14 * 3_600_000));
    assert!(!quiet_at(&quiet, 14 * 3_600_000 - 1));
    quiet.time_zone = "America/New_York".into();
    quiet.start_minute = 60;
    quiet.end_minute = 120;
    for utc in ["2025-11-02T05:30:00Z", "2025-11-02T06:30:00Z"] {
        assert!(
            utc.parse::<jiff::Timestamp>()
                .is_ok_and(|time| quiet_at(&quiet, time.as_millisecond()))
        );
    }
    quiet.time_zone = "not/a_zone".into();
    assert!(!valid_preferences(&Preferences {
        quiet_hours: Some(quiet),
        ..Preferences::default()
    }));
}
