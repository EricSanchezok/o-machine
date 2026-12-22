// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Plan a bounded reading before contacting the provider. A short first phrase
//! gets the speaker moving while the next phrase synthesizes.

use super::{RoamieError, RuntimeError, RuntimeResult};
use om_ext_speech::{MAX_READING_PARTS, MAX_TEXT_CHARACTERS, ReadingMode};

const OPENING_WEIGHT: usize = 48;
const MIN_CLAUSE_WEIGHT: usize = 12;

pub fn split_for_reading(text: &str, mode: ReadingMode) -> RuntimeResult<Vec<String>> {
    let mut remaining = text.trim();
    if remaining.is_empty() {
        return Err(RoamieError::EmptyMessage.into());
    }
    let mut parts = Vec::new();
    while !remaining.is_empty() {
        if parts.len() == MAX_READING_PARTS {
            return Err(RuntimeError::AtCapacity);
        }
        let end = phrase_boundary(remaining, MAX_TEXT_CHARACTERS);
        parts.push(remaining[..end].trim_end().to_owned());
        remaining = remaining[end..].trim_start();
    }

    // A streaming provider can start speaking without an extra request.
    // Never shrink the original reading budget to buy a quicker first sound.
    // Leave short answers and the last available slot alone.
    if matches!(mode, ReadingMode::WholeParts { .. })
        && parts.len() < MAX_READING_PARTS
        && weight(&parts[0]) > OPENING_WEIGHT
    {
        let first = &parts[0];
        let end = phrase_boundary(first, OPENING_WEIGHT);
        let tail = first[end..].trim_start();
        if weight(first[..end].trim_end()) >= MIN_CLAUSE_WEIGHT
            && weight(tail) >= MIN_CLAUSE_WEIGHT
            && can_split_at(first, end)
        {
            let tail = tail.to_owned();
            let head_len = first[..end].trim_end().len();
            parts[0].truncate(head_len);
            parts.insert(1, tail);
        }
    }
    Ok(parts)
}

fn weight(text: &str) -> usize {
    text.chars().map(character_weight).sum()
}

fn character_weight(character: char) -> usize {
    if character.is_ascii() { 1 } else { 2 }
}

fn can_split_at(text: &str, offset: usize) -> bool {
    let before = text[..offset].chars().next_back();
    let after = text[offset..].chars().next();
    !matches!((before, after), (Some(a), Some(b)) if a.is_ascii_alphanumeric() && b.is_ascii_alphanumeric())
}

fn phrase_boundary(text: &str, budget: usize) -> usize {
    let mut used = 0;
    let mut end = 0;
    let mut sentence = None;
    let mut clause = None;
    let mut word = None;
    let mut chars = text.char_indices().peekable();
    while let Some((offset, character)) = chars.next() {
        used += character_weight(character);
        if used > budget {
            return sentence.or(clause).or(word).unwrap_or(end);
        }
        end = offset + character.len_utf8();
        let followed_by_space = chars.peek().is_none_or(|(_, c)| c.is_whitespace());
        match character {
            '。' | '！' | '？' | '?' | '!' | '\n' => sentence = Some(end),
            '.' if followed_by_space => sentence = Some(end),
            '，' | '；' | '、' if used >= MIN_CLAUSE_WEIGHT => clause = Some(end),
            ',' | ';' if used >= MIN_CLAUSE_WEIGHT && followed_by_space => clause = Some(end),
            c if c.is_whitespace() => word = Some(end),
            _ => {}
        }
        if budget == OPENING_WEIGHT
            && used >= MIN_CLAUSE_WEIGHT
            && (sentence == Some(end) || clause == Some(end))
        {
            return end;
        }
    }
    end
}
