// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure UTF-8 boundary-safe text splitting, head/tail excerpting, truncation, and whitespace helpers
//! shared across `capability`, `runtime`, and `bot` without inverting subdomain dependencies.

/// Splits `text` into UTF-8-safe head and tail slices each bounded by `preview_budget` bytes,
/// returning `(head, tail, head_end_byte, tail_start_byte)`.
pub(crate) fn split_head_tail(text: &str, preview_budget: usize) -> (&str, &str, usize, usize) {
    let total_bytes = text.len();
    let head_end = text.floor_char_boundary(preview_budget.min(total_bytes));
    let tail_start = text
        .ceil_char_boundary(total_bytes.saturating_sub(preview_budget))
        .max(head_end);
    (&text[..head_end], &text[tail_start..], head_end, tail_start)
}

/// Bounds `text` to approximately `max_bytes` UTF-8 bytes by preserving equal head and tail slices
/// separated by `marker`.
pub(crate) fn excerpt_head_tail(text: &str, max_bytes: usize, marker: &str) -> String {
    if text.len() <= max_bytes {
        return text.to_owned();
    }
    let half = max_bytes.saturating_sub(marker.len()) / 2;
    let (head, tail, _, _) = split_head_tail(text, half);
    format!("{head}{marker}{tail}")
}

/// Truncates `text` to at most `max_bytes` UTF-8 bytes on a valid character boundary, appending
/// `suffix` whenever `max_bytes > suffix.len()`.
pub(crate) fn truncate_utf8(text: &str, max_bytes: usize, suffix: &str) -> String {
    if text.len() <= max_bytes {
        return text.to_owned();
    }
    if max_bytes <= suffix.len() {
        let end = text.floor_char_boundary(max_bytes);
        return text[..end].to_owned();
    }
    let end = text.floor_char_boundary(max_bytes - suffix.len());
    let mut out = String::with_capacity(end + suffix.len());
    out.push_str(&text[..end]);
    out.push_str(suffix);
    out
}

/// Collapses runs of Unicode whitespace into single ASCII spaces and trims leading/trailing space.
pub(crate) fn collapse_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}
