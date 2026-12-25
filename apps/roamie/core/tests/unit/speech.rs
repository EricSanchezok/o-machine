// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use o_machine_roamie_core::{
    RoamieError,
    runtime::{RuntimeError, append_part_text, split_for_reading},
};
use om_ext_speech::{ReadingMode, SpeechReader};

#[test]
fn the_first_phrase_can_play_early_without_fragmenting_short_answers_or_numbers()
-> Result<(), RuntimeError> {
    let mode = ReadingMode::WholeParts { revision: 1 };
    let short = "好的，那我们明天见。";
    assert_eq!(split_for_reading(short, mode)?, [short]);
    for short in [
        "Your message arrived. We can keep talking now.",
        "好的。我们开始吧。",
    ] {
        assert_eq!(split_for_reading(short, mode)?, [short]);
    }
    let greeting =
        "Hi! Here is the first sentence. The rest of the reply follows in the next sentence.";
    assert_eq!(
        split_for_reading(greeting, mode)?[0],
        "Hi! Here is the first sentence."
    );
    let chinese = "今天下午天气很好，适合和朋友们一起去公园野餐，记得带上水和防晒霜。";
    assert_eq!(
        split_for_reading(chinese, ReadingMode::Progressive)?,
        [chinese]
    );
    let parts = split_for_reading(chinese, mode)?;
    assert_eq!(parts[0], "今天下午天气很好，");
    assert_eq!(parts.concat(), chinese);
    let english = "The total is 1,234.56 dollars, including taxes and all standard delivery fees.";
    assert_eq!(
        split_for_reading(english, mode)?[0],
        "The total is 1,234.56 dollars,"
    );
    let full = "字".repeat(60 * 32);
    assert_eq!(split_for_reading(&full, mode)?.concat(), full);
    Ok(())
}

#[test]
fn reading_preserves_words_and_unicode_without_silent_truncation() -> Result<(), RuntimeError> {
    let mode = ReadingMode::WholeParts { revision: 1 };
    let text = format!(
        "Hello there! {}。 我们下午见。{}",
        "你好👋".repeat(60),
        " Friday".repeat(30)
    );
    let parts = split_for_reading(&text, mode)?;
    assert!(parts.len() > 3);
    assert_eq!(parts[0], "Hello there!");
    assert!(
        parts
            .iter()
            .all(|item| !item.is_empty() && item.chars().count() <= 120)
    );
    assert_eq!(parts.concat().replace(' ', ""), text.replace(' ', ""));
    assert_eq!(
        split_for_reading(&"长".repeat(5000), mode),
        Err(RuntimeError::AtCapacity)
    );
    assert!(split_for_reading(" \t", mode).is_err());
    Ok(())
}

#[test]
fn opening_phrase_keeps_quotes_urls_repeated_punctuation_and_whole_words()
-> Result<(), RuntimeError> {
    let mode = ReadingMode::WholeParts { revision: 1 };

    let zh_quote = "他说：“今天天气真的很好。”然后我们就一起出门去公园散步了。";
    let parts = split_for_reading(zh_quote, mode)?;
    assert_eq!(parts[0], "他说：“今天天气真的很好。”");
    assert_eq!(parts.concat(), zh_quote);

    let en_quote = "He asked \"Are you ready?\" and waited patiently for her answer.";
    let parts = split_for_reading(en_quote, mode)?;
    assert_eq!(parts[0], "He asked \"Are you ready?\"");
    assert_eq!(parts[1], "and waited patiently for her answer.");

    let repeated = "That is amazing!! Let me explain the rest of the plan right now.";
    let parts = split_for_reading(repeated, mode)?;
    assert_eq!(parts[0], "That is amazing!!");
    assert_eq!(parts[1], "Let me explain the rest of the plan right now.");

    let with_url = "Check https://example.com/search?q=1&sort=desc for the updated details.";
    let parts = split_for_reading(with_url, mode)?;
    assert_eq!(parts[0], "Check https://example.com/search?q=1&sort=desc");
    assert_eq!(parts[1], "for the updated details.");

    let unpunctuated_zh = "今天天气非常好我想和大家一起去市中心的科技博物馆参观一下展览";
    assert_eq!(split_for_reading(unpunctuated_zh, mode)?, [unpunctuated_zh]);

    let long_non_ascii_word = "Überraschungsmomentenveranstaltungsgemeinschaftsordnung";
    assert_eq!(
        split_for_reading(long_non_ascii_word, mode)?,
        [long_non_ascii_word]
    );

    let short_greeting = format!("Hi! {}", "word ".repeat(14).trim_end());
    let parts = split_for_reading(&short_greeting, mode)?;
    assert_eq!(parts.len(), 2);
    assert!(parts[0].len() >= 12 && parts[0].starts_with("Hi! word"));

    let short_line =
        "1234567890.\nSecond sentence here, and much more text follows right after it.";
    let parts = split_for_reading(short_line, mode)?;
    assert_eq!(parts[0], "1234567890.\nSecond sentence here,");
    assert_eq!(parts[1], "and much more text follows right after it.");

    Ok(())
}

#[test]
fn control_characters_are_stripped_so_every_part_stays_valid() -> Result<(), RuntimeError> {
    let mode = ReadingMode::WholeParts { revision: 1 };
    let parts = split_for_reading("Hello\x07\x1b world", mode)?;
    assert_eq!(parts, ["Hello world"]);
    assert!(SpeechReader::new("speech".into(), "a".repeat(32), parts, mode).is_ok());
    assert_eq!(
        split_for_reading("\x07 \t\x1b", mode),
        Err(RoamieError::EmptyMessage.into())
    );
    Ok(())
}

#[test]
fn join_spacing_preserves_western_punctuation_and_unicode_letters() {
    let join = |parts: &[&str]| {
        let mut text = String::new();
        for part in parts {
            append_part_text(&mut text, part);
        }
        text
    };
    assert_eq!(join(&["Hello,", "café", "latte."]), "Hello, café latte.");
    assert_eq!(join(&["Hello", ",", "world", "!"]), "Hello, world!");
    assert_eq!(join(&["(", "quoted", ")"]), "(quoted)");
    assert_eq!(
        join(&["明天上午", "改到下午三点", "三点，meeting 42"]),
        "明天上午改到下午三点三点，meeting 42"
    );
    assert_eq!(join(&["  ", "first", "\t", "second "]), "first second");
}
