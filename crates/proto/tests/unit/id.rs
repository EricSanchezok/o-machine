// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Validated `Arc<str>` domain identifier contracts (`SourceId`, `BlobId`, `BotId`).

use std::collections::HashMap;

use proto::{BlobId, BotId, IdError, SourceId};
use serde_json::json;

use crate::TestResult;

#[test]
fn domain_ids_reject_empty_whitespace_and_support_borrowed_lookup() -> TestResult {
    for raw in ["", "   ", "\t\n "] {
        assert_eq!(SourceId::new(raw), Err(IdError::Empty));
        assert_eq!(BlobId::new(raw), Err(IdError::Empty));
        assert_eq!(BotId::new(raw), Err(IdError::Empty));
    }
    for invalid in ["\"\"", "\"   \"", "\"\\n\\t\""] {
        assert!(serde_json::from_str::<SourceId>(invalid).is_err());
        assert!(serde_json::from_str::<BlobId>(invalid).is_err());
        assert!(serde_json::from_str::<BotId>(invalid).is_err());
    }

    let bot_id = BotId::new("bot_mc_01")?;
    assert_eq!(serde_json::to_value(&bot_id)?, json!("bot_mc_01"));

    let source_id = SourceId::new("feishu:work")?;
    let mut routes = HashMap::new();
    routes.insert(source_id, "active");
    assert_eq!(routes.get("feishu:work"), Some(&"active"));
    Ok(())
}

#[test]
fn bot_label_validators_extension_prefix_and_bot_updated_signal() -> TestResult {
    use std::collections::BTreeMap;

    use proto::signal::{Signal, SignalFilter, SignalTopic};
    use proto::store::{
        BotStatus, BotSummary, MAX_BOT_LABELS, is_valid_bot_label_key, is_valid_bot_label_value,
        normalize_bot_label_patch, normalize_bot_labels,
    };
    use proto::{ExtensionId, ReasoningEffort};

    let ext = ExtensionId::new("workspace")?;
    assert_eq!(ext.label_prefix(), "ext:workspace:");
    assert_eq!(ext.label_prefix(), ext.state_prefix());
    assert_eq!(ext.label_prefix(), ext.slot_prefix());

    for valid in ["a", "project", "ext:workspace:root", "app.v1/repo_name-2"] {
        assert!(is_valid_bot_label_key(valid), "expected valid key: {valid}");
    }
    for invalid in [
        "",
        "Upper",
        "-bad",
        "bad-",
        "a..b",
        "a//b",
        "has space",
        &"a".repeat(65),
    ] {
        assert!(
            !is_valid_bot_label_key(invalid),
            "expected invalid key: {invalid}"
        );
    }
    assert!(is_valid_bot_label_value("helios/v1"));
    assert!(!is_valid_bot_label_value(""));
    assert!(!is_valid_bot_label_value(" padded "));
    assert!(!is_valid_bot_label_value("line\nbreak"));
    assert!(!is_valid_bot_label_value(&"x".repeat(129)));

    let normalized = normalize_bot_labels(BTreeMap::from([(
        "project".to_owned(),
        "  helios  ".to_owned(),
    )]))
    .map_err(|e| format!("normalize failed: {e}"))?;
    assert_eq!(
        normalized.get("project").map(String::as_str),
        Some("helios")
    );

    let too_many: BTreeMap<String, String> = (0..=MAX_BOT_LABELS)
        .map(|i| (format!("k{i}"), "v".to_owned()))
        .collect();
    assert!(normalize_bot_labels(too_many).is_err());

    let patch = normalize_bot_label_patch(BTreeMap::from([
        ("env".to_owned(), Some(" prod ".to_owned())),
        ("old".to_owned(), None),
    ]))
    .map_err(|e| format!("patch normalize failed: {e}"))?;
    assert_eq!(patch.get("env").and_then(|v| v.as_deref()), Some("prod"));
    assert_eq!(patch.get("old"), Some(&None));

    let bot_id = BotId::new("bot_lbl_1")?;
    let sig = Signal::BotUpdated {
        bot: Box::new(BotSummary {
            id: bot_id.clone(),
            owner: None,
            name: "coder".to_owned(),
            role: "dev".to_owned(),
            model: Some("smart".to_owned()),
            reasoning_effort: Some(ReasoningEffort::High),
            labels: normalized,
            mounted_groups: proto::MountedScope::All,
            mounted_skills: proto::MountedScope::All,
            status: BotStatus::Idle,
            status_note: None,
            updated_at: 42,
        }),
    };
    assert_eq!(sig.topic(), SignalTopic::Bots);
    assert_eq!(sig.bot_id(), Some("bot_lbl_1"));
    let filter = SignalFilter::topics([SignalTopic::Bots]).with_bot_ids([bot_id]);
    assert!(filter.matches(&sig));
    Ok(())
}
