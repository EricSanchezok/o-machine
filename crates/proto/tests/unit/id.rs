// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Validated `Arc<str>` domain identifier contracts (`SourceId`, `BlobId`, `JobId`).

use std::collections::HashMap;

use proto::{BlobId, IdError, JobId, SourceId};
use serde_json::json;

use crate::TestResult;

#[test]
fn domain_ids_reject_empty_whitespace_and_share_allocations() -> TestResult {
    for raw in ["", "   ", "\t\n "] {
        assert_eq!(SourceId::new(raw), Err(IdError::Empty));
        assert_eq!(BlobId::new(raw), Err(IdError::Empty));
        assert_eq!(JobId::new(raw), Err(IdError::Empty));
    }
    for invalid in ["\"\"", "\"   \"", "\"\\n\\t\""] {
        assert!(serde_json::from_str::<SourceId>(invalid).is_err());
        assert!(serde_json::from_str::<BlobId>(invalid).is_err());
        assert!(serde_json::from_str::<JobId>(invalid).is_err());
    }

    let source_id = SourceId::new("feishu:work")?;
    let source_clone = source_id.clone();
    assert!(source_id.ptr_eq(&source_clone));
    assert_eq!(serde_json::to_value(&source_id)?, json!("feishu:work"));

    let mut routes = HashMap::new();
    routes.insert(source_id, "active");
    assert_eq!(routes.get("feishu:work"), Some(&"active"));
    Ok(())
}
