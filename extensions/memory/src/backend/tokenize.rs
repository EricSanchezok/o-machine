// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure deterministic CJK-bigram + Latin tokenizer for SQLite `FTS5` indexing, query construction,
//! lexical term coverage calculation, and reversible alias/content normalization.

use std::collections::BTreeSet;

/// Maximum distinct query tokens emitted into a single `FTS5` `MATCH` expression.
const MAX_FTS_QUERY_TOKENS: usize = 24;

const STOP_WORDS_EN: &[&str] = &[
    "a", "an", "and", "are", "as", "at", "be", "but", "by", "do", "does", "did", "for", "from",
    "had", "has", "have", "how", "i", "in", "is", "it", "its", "me", "my", "of", "on", "or", "our",
    "so", "that", "the", "their", "them", "there", "these", "they", "this", "to", "was", "we",
    "were", "what", "when", "where", "which", "who", "why", "will", "with", "you", "your",
];

const STOP_BIGRAMS_ZH: &[&str] = &[
    "什么",
    "怎么",
    "一下",
    "一个",
    "这个",
    "那个",
    "我们",
    "你们",
    "他们",
    "可以",
    "请问",
    "帮我",
    "告诉",
    "一下",
    "是不是",
    "有没有",
    "的话",
    "时候",
    "因为",
    "所以",
];

/// Returns `true` when `ch` belongs to a CJK Unified Ideograph, Kana, or Hangul block where
/// overlapping character bigrams provide reliable dictionary-free recall.
#[inline]
#[must_use]
pub fn is_cjk_char(ch: char) -> bool {
    matches!(
        ch as u32,
        0x3040..=0x309F // Hiragana
            | 0x30A0..=0x30FF // Katakana
            | 0x3400..=0x4DBF // CJK Extension A
            | 0x4E00..=0x9FFF // CJK Unified Ideographs
            | 0xAC00..=0xD7AF // Hangul Syllables
            | 0xF900..=0xFAFF // CJK Compatibility Ideographs
            | 0x20000..=0x2A6DF // CJK Extension B
    )
}

/// Tokenizes arbitrary UTF-8 text into lowercase Latin/alphanumeric words plus overlapping CJK
/// character bigrams (and single-char CJK unigrams for 1-char CJK runs).
#[must_use]
pub fn extract_tokens(text: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut ascii_buf = String::new();
    let mut cjk_buf: Vec<char> = Vec::new();

    for ch in text.chars() {
        if is_cjk_char(ch) {
            flush_ascii(&mut ascii_buf, &mut tokens);
            cjk_buf.push(ch);
        } else if ch.is_alphanumeric() || ch == '_' {
            flush_cjk(&mut cjk_buf, &mut tokens);
            for lower in ch.to_lowercase() {
                ascii_buf.push(lower);
            }
        } else {
            flush_ascii(&mut ascii_buf, &mut tokens);
            flush_cjk(&mut cjk_buf, &mut tokens);
        }
    }
    flush_ascii(&mut ascii_buf, &mut tokens);
    flush_cjk(&mut cjk_buf, &mut tokens);
    tokens
}

/// Formats space-separated `FTS5` tokens stored in `memories_fts.content_tokens`.
#[must_use]
pub fn tokenize_for_fts(text: &str) -> String {
    extract_tokens(text).join(" ")
}

/// Extracts meaningful deduplicated query tokens (stop-words removed, bounded to
/// [`MAX_FTS_QUERY_TOKENS`]).
#[must_use]
pub fn extract_query_tokens(query: &str) -> Vec<String> {
    let raw = extract_tokens(query);
    let mut seen = BTreeSet::new();
    let mut filtered = Vec::new();

    for tok in &raw {
        if is_stop_token(tok) {
            continue;
        }
        if seen.insert(tok.clone()) {
            filtered.push(tok.clone());
            if filtered.len() >= MAX_FTS_QUERY_TOKENS {
                break;
            }
        }
    }

    // If every token was a stop word (e.g. a very short query), keep raw unique tokens so
    // explicit searches still match verbatim terms.
    if filtered.is_empty() {
        for tok in raw {
            if seen.insert(tok.clone()) {
                filtered.push(tok);
                if filtered.len() >= MAX_FTS_QUERY_TOKENS {
                    break;
                }
            }
        }
    }
    filtered
}

/// Builds a safe quoted `FTS5` `MATCH` expression joined by `OR` (e.g. `"rust" OR "深色" OR "色主"`).
#[must_use]
pub fn build_fts_match_query(query: &str) -> Option<String> {
    let tokens = extract_query_tokens(query);
    if tokens.is_empty() {
        return None;
    }
    let quoted: Vec<String> = tokens
        .into_iter()
        .map(|tok| format!("\"{}\"", tok.replace('"', "\"\"")))
        .collect();
    Some(quoted.join(" OR "))
}

/// Computes the fraction of meaningful query tokens present in `doc_text` (`0.0..=1.0`),
/// used by calibrated abstention when cross-encoder reranking is unavailable.
#[must_use]
#[allow(clippy::cast_precision_loss)]
pub fn lexical_term_coverage(query_tokens: &[String], doc_text: &str) -> f32 {
    if query_tokens.is_empty() {
        return 0.0;
    }
    let doc_tokens: BTreeSet<String> = extract_tokens(doc_text).into_iter().collect();
    let hits = query_tokens
        .iter()
        .filter(|tok| doc_tokens.contains(tok.as_str()))
        .count();
    hits as f32 / query_tokens.len() as f32
}

/// Produces a normalized content key for exact-text write-time deduplication.
#[must_use]
pub fn normalize_content(text: &str) -> String {
    text.split_whitespace()
        .map(str::to_lowercase)
        .collect::<Vec<_>>()
        .join(" ")
}

/// Produces a canonical lookup key stored in `entity_aliases.alias_norm`.
#[must_use]
pub fn normalize_alias(raw: &str) -> String {
    raw.split_whitespace()
        .map(str::to_lowercase)
        .collect::<Vec<_>>()
        .join(" ")
}

fn flush_ascii(buf: &mut String, out: &mut Vec<String>) {
    if buf.is_empty() {
        return;
    }
    // Keep words of length >= 2 or numeric tokens so single-letter punctuation noise is ignored.
    if buf.chars().count() >= 2 || buf.chars().all(|c| c.is_ascii_digit()) {
        out.push(std::mem::take(buf));
    } else {
        buf.clear();
    }
}

fn flush_cjk(buf: &mut Vec<char>, out: &mut Vec<String>) {
    if buf.is_empty() {
        return;
    }
    if buf.len() == 1 {
        out.push(buf[0].to_string());
    } else {
        for pair in buf.windows(2) {
            let mut bigram = String::with_capacity(8);
            bigram.push(pair[0]);
            bigram.push(pair[1]);
            out.push(bigram);
        }
    }
    buf.clear();
}

fn is_stop_token(token: &str) -> bool {
    STOP_WORDS_EN.contains(&token) || STOP_BIGRAMS_ZH.contains(&token)
}
