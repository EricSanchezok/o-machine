// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use proto::compat::{Upcast, WIRE_SCHEMA_VERSION, from_json_upcast};
use serde::Deserialize;

use crate::TestResult;

#[derive(Debug, PartialEq, Eq)]
struct ModernNote {
    content: String,
    format: String,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum NoteCompat {
    Modern { content: String, format: String },
    LegacyV1 { body: String },
}

impl Upcast<ModernNote> for NoteCompat {
    fn upcast(self) -> ModernNote {
        match self {
            Self::Modern { content, format } => ModernNote { content, format },
            Self::LegacyV1 { body } => ModernNote {
                content: body,
                format: "plain".to_owned(),
            },
        }
    }
}

#[test]
fn proto_compat_upcasts_legacy_json_payloads_on_read() -> TestResult {
    assert_eq!(WIRE_SCHEMA_VERSION, 1);

    let legacy: ModernNote = from_json_upcast::<NoteCompat, _>(r#"{"body":"hello v1"}"#)?;
    assert_eq!(
        legacy,
        ModernNote {
            content: "hello v1".to_owned(),
            format: "plain".to_owned(),
        }
    );

    let modern: ModernNote =
        from_json_upcast::<NoteCompat, _>(r#"{"content":"hello v2","format":"markdown"}"#)?;
    assert_eq!(
        modern,
        ModernNote {
            content: "hello v2".to_owned(),
            format: "markdown".to_owned(),
        }
    );
    assert_eq!(
        modern.upcast(),
        ModernNote {
            content: "hello v2".to_owned(),
            format: "markdown".to_owned(),
        }
    );
    Ok(())
}
