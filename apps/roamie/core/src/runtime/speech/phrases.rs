// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Plan a bounded reading before contacting the provider. A short first phrase
//! gets the speaker moving while the next phrase synthesizes.

use super::{RoamieError, RuntimeError, RuntimeResult};
use om_ext_speech::{MAX_READING_PARTS, MAX_TEXT_CHARACTERS, ReadingMode};
use std::borrow::Cow;

const OPENING_WEIGHT: usize = 48;
const MIN_CLAUSE_WEIGHT: usize = 12;

pub fn split_for_reading(text: &str, mode: ReadingMode) -> RuntimeResult<Vec<String>> {
    let sanitized = strip_control_chars(text);
    let mut remaining = sanitized.trim();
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
        && let Some(end) = opening_clause_boundary(&parts[0])
    {
        let first = &parts[0];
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

fn strip_control_chars(text: &str) -> Cow<'_, str> {
    if !text.chars().any(|c| c.is_control() && !c.is_whitespace()) {
        return Cow::Borrowed(text);
    }
    Cow::Owned(
        text.chars()
            .filter(|&c| !c.is_control() || c.is_whitespace())
            .collect(),
    )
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
    !matches!((before, after), (Some(a), Some(b)) if a.is_alphanumeric() && b.is_alphanumeric())
}

fn is_closing_punctuation(character: char) -> bool {
    matches!(
        character,
        '"' | '\'' | ')' | ']' | '”' | '’' | '」' | '』' | '）' | '】' | '》'
    )
}

fn is_ascii_terminator_follower(after: Option<char>) -> bool {
    after.is_none_or(|c| c.is_whitespace() || !c.is_ascii())
}

fn consume_trailing(
    chars: &std::iter::Peekable<std::str::CharIndices<'_>>,
    mut end: usize,
    mut used: usize,
    budget: usize,
    allow_ascii_period: bool,
) -> Option<(usize, Option<char>)> {
    let mut lookahead = chars.clone();
    while let Some(&(offset, next)) = lookahead.peek() {
        let trailing = is_closing_punctuation(next)
            || matches!(next, '。' | '！' | '？' | '?' | '!')
            || (allow_ascii_period && next == '.');
        if !trailing {
            break;
        }
        let next_used = used + character_weight(next);
        if next_used > budget {
            return None;
        }
        used = next_used;
        end = offset + next.len_utf8();
        lookahead.next();
    }
    let after = lookahead.peek().map(|&(_, c)| c);
    Some((end, after))
}

fn sentence_boundary_end(
    character: char,
    chars: &std::iter::Peekable<std::str::CharIndices<'_>>,
    end: usize,
    used: usize,
    budget: usize,
) -> Option<usize> {
    match character {
        '\n' => Some(end),
        '。' | '！' | '？' => {
            consume_trailing(chars, end, used, budget, false).map(|(extended, _)| extended)
        }
        '?' | '!' | '.' => {
            let (extended, after) = consume_trailing(chars, end, used, budget, character == '.')?;
            is_ascii_terminator_follower(after).then_some(extended)
        }
        _ => None,
    }
}

fn clause_boundary_end(
    character: char,
    chars: &std::iter::Peekable<std::str::CharIndices<'_>>,
    end: usize,
    used: usize,
    budget: usize,
) -> Option<usize> {
    match character {
        '，' | '；' | '、' => {
            consume_trailing(chars, end, used, budget, false).map(|(extended, _)| extended)
        }
        ',' | ';' => {
            let (extended, after) = consume_trailing(chars, end, used, budget, false)?;
            is_ascii_terminator_follower(after).then_some(extended)
        }
        _ => None,
    }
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
        if let Some(boundary) = sentence_boundary_end(character, &chars, end, used, budget) {
            sentence = Some(boundary);
        } else if used >= MIN_CLAUSE_WEIGHT
            && let Some(boundary) = clause_boundary_end(character, &chars, end, used, budget)
        {
            clause = Some(boundary);
        } else if character.is_whitespace() {
            word = Some(end);
        }
    }
    end
}

fn opening_clause_boundary(text: &str) -> Option<usize> {
    let mut used = 0;
    let mut word = None;
    let mut chars = text.char_indices().peekable();
    while let Some((offset, character)) = chars.next() {
        used += character_weight(character);
        if used > OPENING_WEIGHT {
            return word;
        }
        let end = offset + character.len_utf8();
        if let Some(boundary) = sentence_boundary_end(character, &chars, end, used, OPENING_WEIGHT)
            && weight(text[..boundary].trim_end()) >= MIN_CLAUSE_WEIGHT
        {
            return Some(boundary);
        }
        if let Some(boundary) = clause_boundary_end(character, &chars, end, used, OPENING_WEIGHT)
            && weight(text[..boundary].trim_end()) >= MIN_CLAUSE_WEIGHT
        {
            return Some(boundary);
        }
        if character.is_whitespace() && weight(text[..end].trim_end()) >= MIN_CLAUSE_WEIGHT {
            word = Some(end);
        }
    }
    None
}
