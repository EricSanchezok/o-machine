// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use o_machine_roamie_core::runtime::{RuntimeError, split_for_reading};

#[test]
fn reading_preserves_words_and_unicode_without_silent_truncation() -> Result<(), RuntimeError> {
    let text = format!(
        "Hello there! {}。 我们下午见。{}",
        "你好👋".repeat(60),
        " Friday".repeat(30)
    );
    let parts = split_for_reading(&text)?;
    assert!(parts.len() > 3);
    assert_eq!(parts[0], "Hello there!");
    assert!(
        parts
            .iter()
            .all(|item| !item.is_empty() && item.chars().count() <= 120)
    );
    assert_eq!(parts.concat().replace(' ', ""), text.replace(' ', ""));
    assert_eq!(
        split_for_reading(&"长".repeat(5000)),
        Err(RuntimeError::AtCapacity)
    );
    assert!(split_for_reading(" \t").is_err());
    Ok(())
}
