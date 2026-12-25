// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
use om_ext_location::contract::{
    LocationFix, LocationPermission, LocationWatchRequest, MAX_OBSERVATION_AGE_MS,
    is_valid_location_id,
};
use serde_json::json;

#[test]
fn passive_reports_have_no_channel_for_an_exact_fix() -> Result<(), &'static str> {
    let fix = LocationFix {
        latitude: 31.234_567,
        longitude: -121.499_876,
        accuracy_m: 315.0,
        observed_age_ms: 1234,
    };
    let coarse = fix.coarse().ok_or("valid fix rejected")?;
    assert_eq!(coarse.latitude_e2, 3123);
    assert_eq!(coarse.longitude_e2, -12150);
    assert_eq!(coarse.accuracy_km, 2);
    assert_eq!(coarse.observed_age_ms, 1234);
    let mut report = json!({
        "platform":"ios","installation":"a".repeat(32),"permission":"approximate","coarse":coarse,"wait_ms":15000
    });
    assert!(serde_json::from_value::<LocationWatchRequest>(report.clone()).is_ok());
    report["coarse"]["fix"] = json!(fix);
    assert!(serde_json::from_value::<LocationWatchRequest>(report).is_err());
    Ok(())
}

#[test]
fn reject_bad_sensor_values_before_rounding() {
    let base = LocationFix {
        latitude: 90.0,
        longitude: -180.0,
        accuracy_m: 1.0,
        observed_age_ms: 0,
    };
    assert!(base.coarse().is_some_and(|p| p.valid()));
    assert!(
        LocationFix {
            observed_age_ms: MAX_OBSERVATION_AGE_MS,
            ..base
        }
        .coarse()
        .is_some_and(|p| p.valid())
    );
    for bad in [
        LocationFix {
            latitude: f64::NAN,
            ..base
        },
        LocationFix {
            longitude: 180.01,
            ..base
        },
        LocationFix {
            accuracy_m: -0.1,
            ..base
        },
        LocationFix {
            observed_age_ms: MAX_OBSERVATION_AGE_MS + 1,
            ..base
        },
    ] {
        assert!(bad.coarse().is_none());
    }
}

#[test]
fn validate_location_ids_and_permission_sampling() {
    assert!(is_valid_location_id(&"0123456789abcdef".repeat(2)));
    assert!(!is_valid_location_id(&"A".repeat(32)));
    assert!(!is_valid_location_id("short"));
    assert!(LocationPermission::Precise.can_sample());
    assert!(LocationPermission::Approximate.can_sample());
    assert!(!LocationPermission::Undetermined.can_sample());
    assert!(!LocationPermission::Denied.can_sample());
}
