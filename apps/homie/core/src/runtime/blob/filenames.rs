// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Filename policy for native opening, revealing, and explicit downloads.

use std::path::Path;

const MAX_DOWNLOAD_FILENAME_BYTES: usize = 180;

/// Returns `true` when `path` carries a macOS executable/application package bundle suffix
/// (such as `.app`, `.workflow`, `.action`, `.pkg`, or `.bundle`).
#[must_use]
pub fn is_macos_package_bundle(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|s| s.to_str()) else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "app"
            | "workflow"
            | "action"
            | "pkg"
            | "mpkg"
            | "bundle"
            | "prefpane"
            | "qlgenerator"
            | "mdimporter"
            | "framework"
            | "plugin"
            | "xpc"
            | "kext"
            | "saver"
            | "wdgt"
            | "osax"
            | "appex"
            | "inetloc"
            | "webloc"
    )
}

/// Returns `true` when `path` has an extension on Homie's safe non-executable preview allowlist
/// (documents, PDF, media, plain text, or archives). Scripts, executables, shortcuts, HTML/SVG,
/// and macOS bundles return `false` so callers reveal them in the file manager instead of running
/// OS `open`/`ShellExecute`.
#[must_use]
pub fn is_safe_native_open_extension(path: &Path) -> bool {
    if is_macos_package_bundle(path) {
        return false;
    }
    let Some(ext) = path.extension().and_then(|s| s.to_str()) else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "png"
            | "jpg"
            | "jpeg"
            | "gif"
            | "webp"
            | "bmp"
            | "tif"
            | "tiff"
            | "ico"
            | "heic"
            | "heif"
            | "avif"
            | "mp3"
            | "wav"
            | "ogg"
            | "m4a"
            | "flac"
            | "aac"
            | "mp4"
            | "mov"
            | "webm"
            | "mkv"
            | "avi"
            | "pdf"
            | "txt"
            | "md"
            | "markdown"
            | "csv"
            | "tsv"
            | "json"
            | "yaml"
            | "yml"
            | "toml"
            | "xml"
            | "log"
            | "rtf"
            | "doc"
            | "docx"
            | "xls"
            | "xlsx"
            | "ppt"
            | "pptx"
            | "odt"
            | "ods"
            | "odp"
            | "pages"
            | "numbers"
            | "key"
            | "epub"
            | "zip"
            | "tar"
            | "gz"
            | "tgz"
            | "bz2"
            | "xz"
            | "7z"
            | "rar"
    )
}

const fn is_bidi_format_char(ch: char) -> bool {
    matches!(
        ch,
        '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
    )
}

fn is_windows_reserved_stem(stem: &str) -> bool {
    let upper = stem.trim_end_matches(['.', ' ']).to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

/// Sanitizes an attachment filename into a safe single path component across macOS, Linux, and
/// Windows, stripping `BiDi` overrides, escaping Windows reserved device names, clamping by UTF-8
/// byte length (leaving headroom for atomic temp and dedup suffixes), and deriving a fallback
/// name/extension from `mime` when absent.
#[must_use]
pub fn sanitize_download_filename(suggested: Option<&str>, mime: Option<&str>) -> String {
    let raw_leaf = suggested
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|s| s.rsplit(['/', '\\']).find(|part| !part.is_empty()))
        .unwrap_or("");

    let mut cleaned: String = raw_leaf
        .chars()
        .filter(|ch| !is_bidi_format_char(*ch))
        .map(|ch| {
            if ch.is_control() || matches!(ch, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
            {
                '_'
            } else {
                ch
            }
        })
        .collect();

    cleaned = cleaned
        .trim_matches(|c: char| c.is_whitespace() || c == '.')
        .to_owned();

    let fallback_ext = mime.and_then(extension_for_mime);

    if cleaned.is_empty() {
        return match fallback_ext {
            Some(ext) => format!("attachment.{ext}"),
            None => "attachment".to_owned(),
        };
    }

    if !cleaned.contains('.')
        && let Some(ext) = fallback_ext
    {
        cleaned.push('.');
        cleaned.push_str(ext);
    }

    let mut clamped = clamp_filename_bytes(&cleaned, MAX_DOWNLOAD_FILENAME_BYTES);
    let (stem, ext) = split_filename_stem_ext(&clamped);
    if is_windows_reserved_stem(stem) {
        let prefixed = format!("_{clamped}");
        clamped = clamp_filename_bytes(&prefixed, MAX_DOWNLOAD_FILENAME_BYTES);
    } else if ext.is_none() && is_windows_reserved_stem(&clamped) {
        clamped = format!("_{clamped}");
    }
    clamped
}

pub(super) fn split_filename_stem_ext(filename: &str) -> (&str, Option<&str>) {
    match filename.rfind('.') {
        Some(idx) if idx > 0 && idx < filename.len() - 1 => {
            (&filename[..idx], Some(&filename[idx..]))
        }
        _ => (filename, None),
    }
}

fn truncate_utf8_bytes(raw: &str, max_bytes: usize) -> &str {
    if raw.len() <= max_bytes {
        return raw;
    }
    let mut end = max_bytes;
    while end > 0 && !raw.is_char_boundary(end) {
        end -= 1;
    }
    &raw[..end]
}

fn clamp_filename_bytes(filename: &str, max_bytes: usize) -> String {
    if filename.len() <= max_bytes {
        return filename.to_owned();
    }
    let (stem, ext) = split_filename_stem_ext(filename);
    let ext_str = ext.unwrap_or("");
    if !ext_str.is_empty() && ext_str.len() < max_bytes {
        let budget = max_bytes - ext_str.len();
        let kept_stem = truncate_utf8_bytes(stem, budget)
            .trim_end_matches(|c: char| c.is_whitespace() || c == '.');
        if kept_stem.is_empty() {
            format!("attachment{ext_str}")
        } else {
            format!("{kept_stem}{ext_str}")
        }
    } else {
        let kept = truncate_utf8_bytes(filename, max_bytes)
            .trim_end_matches(|c: char| c.is_whitespace() || c == '.');
        if kept.is_empty() {
            "attachment".to_owned()
        } else {
            kept.to_owned()
        }
    }
}

fn extension_for_mime(raw_mime: &str) -> Option<&'static str> {
    let base = raw_mime
        .split(';')
        .next()
        .map_or("", str::trim)
        .to_ascii_lowercase();
    match base.as_str() {
        "text/markdown" | "text/x-markdown" => Some("md"),
        "text/plain" => Some("txt"),
        "text/csv" => Some("csv"),
        "text/tab-separated-values" => Some("tsv"),
        "text/html" => Some("html"),
        "text/css" => Some("css"),
        "text/javascript" | "application/javascript" => Some("js"),
        "text/typescript" | "application/typescript" => Some("ts"),
        "text/xml" | "application/xml" => Some("xml"),
        "application/json" => Some("json"),
        "application/yaml" | "text/yaml" | "text/x-yaml" => Some("yaml"),
        "application/toml" | "text/toml" => Some("toml"),
        "application/pdf" => Some("pdf"),
        "application/zip" => Some("zip"),
        "application/gzip" => Some("gz"),
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document" => Some("docx"),
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet" => Some("xlsx"),
        "application/vnd.openxmlformats-officedocument.presentationml.presentation" => Some("pptx"),
        "image/png" => Some("png"),
        "image/jpeg" => Some("jpg"),
        "image/webp" => Some("webp"),
        "image/gif" => Some("gif"),
        "image/svg+xml" => Some("svg"),
        "video/mp4" => Some("mp4"),
        "video/quicktime" => Some("mov"),
        "video/webm" => Some("webm"),
        "audio/mpeg" => Some("mp3"),
        "audio/wav" => Some("wav"),
        "audio/ogg" => Some("ogg"),
        _ => None,
    }
}
