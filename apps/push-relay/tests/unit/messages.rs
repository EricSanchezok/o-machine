// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use om_ext_push::{
    crypto::{Hint, OpaqueId, Receipt, Secret},
    relay::{Address, Language, Provider},
};
use roamie_push_relay::{Alert, now_ms, provider::message};
use serde_json::Value;
use std::collections::HashMap;

fn fixture(language: Language) -> (Address, Alert) {
    let registration = OpaqueId::random();
    let address = Address {
        provider: Provider::Fcm,
        application: "dev.omachine.roamie".into(),
        token: "one-device".into(),
        fcm_target: None,
        web_push: None,
    };
    let alert = Alert {
        language,
        delivery: registration,
        expires_at_ms: now_ms() + 90000,
        hint: Hint::Challenge {
            registration,
            challenge: Secret::generate(),
        }
        .encoded(),
    };
    (address, alert)
}

#[test]
fn fixed_visible_text_and_single_opaque_hint_on_apple_and_google() {
    for language in [Language::En, Language::ZhHans] {
        let (address, alert) = fixture(language);
        let apple = message::apns(&alert);
        let google = message::fcm(&address, &alert, 90);
        let message = &google["message"];
        let prompt = language.verification_body();
        assert_ne!(prompt, language.body());
        assert_eq!(apple["aps"]["alert"]["body"], prompt);
        assert_eq!(apple["aps"]["mutable-content"], 1);
        assert!(apple["aps"].get("sound").is_none());
        assert!(apple["aps"].get("content-available").is_none());
        assert_eq!(apple["roamie_hint"], alert.hint);
        assert_eq!(message["notification"]["body"], prompt);
        assert_eq!(message["token"], address.token);
        assert_eq!(message["data"]["roamie_hint"], alert.hint);
        assert_eq!(message["android"]["ttl"], "90s");
        assert_eq!(
            message["android"]["notification"]["channel_id"],
            message::ANDROID_CHANNEL
        );
        assert_eq!(
            message["android"]["notification"]["click_action"],
            "dev.omachine.roamie.NOTIFICATION_OPEN"
        );
        for body in [apple, google] {
            let wire = body.to_string();
            assert_eq!(wire.matches(&alert.hint).count(), 1);
            assert!(!wire.contains("machine_id"));
            assert!(!wire.contains("conversation"));
        }
    }
}

#[test]
fn apns_challenges_are_silent_while_activity_notifications_include_default_sound()
-> Result<(), Box<dyn std::error::Error>> {
    let (address, challenge_alert) = fixture(Language::En);
    assert!(challenge_alert.hint.starts_with("c1."));
    let silent = message::apns(&challenge_alert);
    assert_eq!(silent["aps"]["alert"]["title"], Language::En.title());
    assert_eq!(
        silent["aps"]["alert"]["body"],
        Language::En.verification_body()
    );
    assert_eq!(silent["aps"]["mutable-content"], 1);
    assert!(silent["aps"].get("sound").is_none());

    let registration = OpaqueId::random();
    let receipt = Receipt {
        id: OpaqueId::random(),
        expires_at_ms: now_ms() + 90_000,
    };
    let notification_alert = Alert {
        language: Language::En,
        delivery: registration,
        expires_at_ms: now_ms() + 90_000,
        hint: receipt.seal(registration, &Secret::generate())?.encoded(),
    };
    assert!(notification_alert.hint.starts_with("n1."));
    let audible = message::apns(&notification_alert);
    assert_eq!(audible["aps"]["alert"]["title"], Language::En.title());
    assert_eq!(audible["aps"]["alert"]["body"], Language::En.body());
    assert_eq!(audible["aps"]["mutable-content"], 1);
    assert_eq!(audible["aps"]["sound"], "default");
    let android = message::huawei(&address, &notification_alert, 90);
    let notification = &android["message"]["android"]["notification"];
    assert_eq!(notification["foreground_show"], true);
    assert_eq!(notification["body"], Language::En.body());
    Ok(())
}

#[test]
fn firebase_target_kind_is_explicit_even_when_identifier_bytes_are_identical()
-> serde_json::Result<()> {
    let (mut address, alert) = fixture(Language::En);
    let legacy = serde_json::to_value(&address)?;
    assert!(legacy.get("fcm_target").is_none());
    address.fcm_target = Some(om_ext_push::relay::FcmTarget::InstallationId);
    let wire = message::fcm(&address, &alert, 60);
    assert_eq!(wire["message"]["fid"], address.token);
    assert!(wire["message"].get("token").is_none());
    let old: Address = serde_json::from_value(legacy)?;
    assert!(old.fcm_target.is_none());
    assert_eq!(
        message::fcm(&old, &alert, 60)["message"]["token"],
        address.token
    );
    Ok(())
}

#[test]
fn oem_messages_bind_single_target_click_and_provider_specific_ttl_units()
-> Result<(), Box<dyn std::error::Error>> {
    let (address, alert) = fixture(Language::ZhHans);
    let intent = format!(
        "intent://notification/{}#Intent;scheme=roamie;package=dev.omachine.roamie;action=android.intent.action.VIEW;end",
        alert.hint
    );
    let huawei = message::huawei(&address, &alert, 90);
    let honor = message::honor(&address, &alert, 90);
    let xiaomi: HashMap<_, _> = message::xiaomi(&address, &alert, 90, "activity")
        .into_iter()
        .collect();
    let oppo = message::oppo(&address, &alert, 90, "activity", Some("TEST"));
    let vivo = message::vivo(&address, &alert, 90, 0, None);
    assert_eq!(huawei["message"]["token"][0], address.token);
    let notification = &huawei["message"]["android"]["notification"];
    let prompt = Language::ZhHans.verification_body();
    assert_eq!(notification["body"], prompt);
    assert_eq!(honor["android"]["notification"]["body"], prompt);
    assert_eq!(xiaomi["description"], prompt);
    assert_eq!(oppo["notification"]["content"], prompt);
    assert_eq!(vivo["content"], prompt);
    assert_eq!(notification["foreground_show"], false);
    assert_eq!(notification["channel_id"], message::ANDROID_CHANNEL);
    let huawei_data: Value = serde_json::from_str(
        huawei["message"]["data"]
            .as_str()
            .ok_or("huawei message.data missing")?,
    )?;
    assert_eq!(huawei_data["roamie_hint"], alert.hint);
    assert_eq!(
        huawei["message"]["android"]["notification"]["click_action"]["intent"],
        intent
    );
    assert_eq!(honor["token"][0], address.token);
    let honor_data: Value =
        serde_json::from_str(honor["data"].as_str().ok_or("honor data missing")?)?;
    assert_eq!(honor_data["roamie_hint"], alert.hint);
    assert_eq!(
        honor["android"]["notification"]["clickAction"]["intent"],
        intent
    );
    assert_eq!(xiaomi["registration_id"], address.token);
    assert_eq!(xiaomi["extra.intent_uri"], intent);
    assert_eq!(xiaomi["time_to_live"], "90000");
    assert_eq!(oppo["target_value"], address.token);
    assert_eq!(
        oppo["notification"]["click_action_url"],
        format!("roamie://notification/{}", alert.hint)
    );
    assert_eq!(oppo["notification"]["off_line_ttl"], 90);
    assert_eq!(oppo["notification"]["category"], "TEST");
    assert_eq!(vivo["regId"], address.token);
    assert_eq!(vivo["skipContent"], intent);
    assert_eq!(vivo["timeToLive"], 900);
    assert!(vivo.get("category").is_none());
    Ok(())
}
