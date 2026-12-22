// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use o_machine_roamie_core::runtime::{RuntimeError, split_for_reading};

#[test]
fn the_first_phrase_can_play_early_without_fragmenting_short_answers_or_numbers()
-> Result<(), RuntimeError> {
    let short = "好的，那我们明天见。";
    assert_eq!(split_for_reading(short)?, [short]);
    for short in [
        "Your message arrived. We can keep talking now.",
        "好的。我们开始吧。",
    ] {
        assert_eq!(split_for_reading(short)?, [short]);
    }
    let greeting =
        "Hi! Here is the first sentence. The rest of the reply follows in the next sentence.";
    assert_eq!(
        split_for_reading(greeting)?[0],
        "Hi! Here is the first sentence."
    );
    let chinese = "今天下午天气很好，适合和朋友们一起去公园野餐，记得带上水和防晒霜。";
    let parts = split_for_reading(chinese)?;
    assert_eq!(parts[0], "今天下午天气很好，");
    assert_eq!(parts.concat(), chinese);
    let english = "The total is 1,234.56 dollars, including taxes and all standard delivery fees.";
    assert_eq!(
        split_for_reading(english)?[0],
        "The total is 1,234.56 dollars,"
    );
    let full = "字".repeat(60 * 32);
    assert_eq!(split_for_reading(&full)?.concat(), full);
    Ok(())
}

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
