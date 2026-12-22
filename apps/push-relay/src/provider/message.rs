// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Provider wire formats compiled from the references in the deployment guide.
//! All human-visible text comes from Language. One target, one opaque hint.

use crate::Alert;
use om_ext_push::relay::{Address, FcmTarget};
use serde_json::{Value, json};

pub const ANDROID_CHANNEL: &str = "roamie.activity";

impl Alert {
    fn is_verification(&self) -> bool {
        self.hint.starts_with("c1.")
    }

    fn body(&self) -> &'static str {
        if self.is_verification() {
            self.language.verification_body()
        } else {
            self.language.body()
        }
    }
}

pub fn apns(alert: &Alert) -> Value {
    let mut aps = json!({
        "alert": {"title": alert.language.title(), "body": alert.body()},
        "mutable-content": 1
    });
    if !alert.is_verification() {
        aps["sound"] = json!("default");
    }
    json!({
        "aps": aps,
        "roamie_hint": alert.hint
    })
}

pub fn fcm(address: &Address, alert: &Alert, ttl: u64) -> Value {
    let target = match address.fcm_target {
        Some(FcmTarget::InstallationId) => "fid",
        None => "token",
    };
    json!({"message":{
        (target):address.token,
        "notification":{"title":alert.language.title(),"body":alert.body()},
        "data":{"roamie_hint":alert.hint},
        "android":{
            "priority":"HIGH","ttl":format!("{ttl}s"),
            "notification":{
                "channel_id":ANDROID_CHANNEL,"tag":alert.delivery.encoded(),
                "click_action":"dev.omachine.roamie.NOTIFICATION_OPEN"
            }
        }
    }})
}

// The data URI carries a strict c1/n1 hint. No destination is accepted from
// Android extras. Only the paired machine can resolve a notification.
fn intent(address: &Address, alert: &Alert) -> String {
    format!(
        "intent://notification/{}#Intent;scheme=roamie;package={};action=android.intent.action.VIEW;end",
        alert.hint, address.application
    )
}

pub fn huawei(address: &Address, alert: &Alert, ttl: u64) -> Value {
    json!({"validate_only":false,"message":{
        "token":[address.token],
        "data":json!({"roamie_hint":alert.hint}).to_string(),
        "android":{"ttl":format!("{ttl}s"),"notification":{
            "title":alert.language.title(),"body":alert.body(),
            "channel_id":ANDROID_CHANNEL,"foreground_show":!alert.is_verification(),
            "click_action":{"type":1,"intent":intent(address,alert)}
        }}
    }})
}

pub fn honor(address: &Address, alert: &Alert, ttl: u64) -> Value {
    json!({
        "token":[address.token],
        "data":json!({"roamie_hint":alert.hint}).to_string(),
        "android":{"ttl":format!("{ttl}s"),"notification":{
            "title":alert.language.title(),"body":alert.body(),
            "clickAction":{"type":1,"intent":intent(address,alert)}
        }}
    })
}

pub fn xiaomi(
    address: &Address,
    alert: &Alert,
    ttl: u64,
    channel: &str,
) -> Vec<(&'static str, String)> {
    // Xiaomi numeric notification IDs are per-device replacement keys.
    let notify_id = alert.delivery.encoded().bytes().fold(0_u32, |id, b| {
        id.wrapping_mul(31).wrapping_add(u32::from(b))
    }) & 0x7fff_ffff;
    vec![
        ("registration_id", address.token.clone()),
        ("restricted_package_name", address.application.clone()),
        ("title", alert.language.title().to_owned()),
        ("description", alert.body().to_owned()),
        ("payload", alert.hint.clone()),
        ("pass_through", "0".into()),
        ("notify_type", "-1".into()),
        ("notify_id", notify_id.to_string()),
        ("time_to_live", (ttl * 1000).to_string()),
        ("extra.notify_effect", "2".into()),
        ("extra.intent_uri", intent(address, alert)),
        ("extra.channel_id", channel.to_owned()),
        ("extra.jobkey", alert.delivery.encoded()),
    ]
}

pub fn oppo(
    address: &Address,
    alert: &Alert,
    ttl: u64,
    channel: &str,
    category: Option<&str>,
) -> Value {
    let mut notification = json!({
        "title":alert.language.title(),"content":alert.body(),
        "channel_id":channel,"click_action_type":5,
        "click_action_url":format!("roamie://notification/{}",alert.hint),
        "off_line":true,"off_line_ttl":ttl,
    });
    if let Some(category) = category {
        notification["category"] = category.into();
    }
    json!({"target_type":2,"target_value":address.token,"notification":notification})
}

pub fn vivo(
    address: &Address,
    alert: &Alert,
    ttl: u64,
    classification: u8,
    category: Option<&str>,
) -> Value {
    let mut body = json!({
        "regId":address.token,"requestId":alert.delivery.encoded(),
        "title":alert.language.title(),"content":alert.body(),"notifyType":1,
        "skipType":4,"skipContent":intent(address,alert),"timeToLive":ttl.max(900),
        "classification":classification,"clientCustomMap":{"roamie_hint":alert.hint},
    });
    if let Some(category) = category {
        body["category"] = category.into();
    }
    body
}
