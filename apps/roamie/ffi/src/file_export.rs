// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! File types for native document pickers, viewers and share sheets.
//! This decision never changes a stored attachment or its history category.

/// The platform decoder chooses the final extension for a verified image.
#[derive(Debug, PartialEq, Eq, uniffi::Enum)]
pub enum FileExport {
    InspectImage,
    UseType { mime: String, suffix: String },
}

// Only these filename hints can be used for an untyped file. Do not
// consult an installed app's file associations for an untrusted suffix.
const KNOWN_FILE_TYPES: &[(&str, &str)] = &[
    ("application/pdf", "pdf"),
    ("text/plain", "txt"),
    ("text/markdown", "md"),
    ("text/csv", "csv"),
    ("text/tab-separated-values", "tsv"),
    ("application/json", "json"),
    ("application/rtf", "rtf"),
    ("application/epub+zip", "epub"),
    ("application/msword", "doc"),
    ("application/vnd.ms-excel", "xls"),
    ("application/vnd.ms-powerpoint", "ppt"),
    (
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "docx",
    ),
    (
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "xlsx",
    ),
    (
        "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        "pptx",
    ),
    ("application/vnd.oasis.opendocument.text", "odt"),
    ("application/vnd.oasis.opendocument.spreadsheet", "ods"),
    ("application/vnd.oasis.opendocument.presentation", "odp"),
    ("application/vnd.apple.pages", "pages"),
    ("application/vnd.apple.numbers", "numbers"),
    ("application/vnd.apple.keynote", "key"),
    ("application/zip", "zip"),
    ("application/gzip", "gz"),
    ("application/x-7z-compressed", "7z"),
    ("application/vnd.rar", "rar"),
    ("application/x-tar", "tar"),
    ("audio/mpeg", "mp3"),
    ("audio/mp4", "m4a"),
    ("audio/ogg", "ogg"),
    ("audio/wav", "wav"),
    ("audio/flac", "flac"),
    ("audio/aac", "aac"),
    ("video/mp4", "mp4"),
    ("video/quicktime", "mov"),
    ("video/webm", "webm"),
    ("video/x-matroska", "mkv"),
];

/// The label has already passed the platform's display-name sanitizer.
/// Return no export for installers or explicitly executable payloads.
#[uniffi::export]
#[must_use]
pub fn file_export(mime: &str, label: &str) -> Option<FileExport> {
    let mime = mime.split(';').next()?.trim().to_ascii_lowercase();
    let hint = label
        .rsplit_once('.')
        .map_or("", |(_, suffix)| suffix.trim());
    if hint.eq_ignore_ascii_case("apk")
        || matches!(
            mime.as_str(),
            "application/vnd.android.package-archive"
                | "application/x-mach-binary"
                | "application/x-msdos-program"
                | "application/x-msdownload"
                | "application/x-executable"
                | "application/x-sh"
                | "application/x-shellscript"
        )
    {
        return None;
    }
    if mime.starts_with("image/") {
        return Some(FileExport::InspectImage);
    }
    let known = KNOWN_FILE_TYPES.iter().copied().find(|(declared, suffix)| {
        mime == *declared
            || (mime == "application/octet-stream" && hint.eq_ignore_ascii_case(suffix))
    });
    let (mime, suffix) = known.unwrap_or_else(|| match mime.as_str() {
        "audio/x-wav" => ("audio/wav", "wav"),
        "text/rtf" => ("application/rtf", "rtf"),
        value if value.starts_with("text/") => ("text/plain", "txt"),
        _ => ("application/octet-stream", "bin"),
    });
    Some(FileExport::UseType {
        mime: mime.into(),
        suffix: suffix.into(),
    })
}
