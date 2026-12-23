// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use o_machine_roamie_ffi::file_export::{FileExport, file_export};

#[test]
fn declarations_win_over_names_and_images_always_require_inspection() {
    for (declared, label, mime, suffix) in [
        (
            " Application/PDF ; version=1",
            "PDF 文档",
            "application/pdf",
            "pdf",
        ),
        ("text/plain", "readme.html", "text/plain", "txt"),
        ("text/plain", "install.sh", "text/plain", "txt"),
        ("text/html", "report.html", "text/plain", "txt"),
        ("text/csv", "data", "text/csv", "csv"),
        ("audio/x-wav", "audio", "audio/wav", "wav"),
        ("application/octet-stream", "report.CSV", "text/csv", "csv"),
        (
            "application/octet-stream",
            "script.sh",
            "application/octet-stream",
            "bin",
        ),
        (
            "application/octet-stream",
            "page.html",
            "application/octet-stream",
            "bin",
        ),
        (
            "application/octet-stream",
            "photo.jpg",
            "application/octet-stream",
            "bin",
        ),
        (
            "application/unknown",
            "setup.exe",
            "application/octet-stream",
            "bin",
        ),
    ] {
        assert_eq!(
            file_export(declared, label),
            Some(FileExport::UseType {
                mime: mime.into(),
                suffix: suffix.into()
            })
        );
    }
    for image in [" image/PnG ; type=foo", "image/heif", "image/svg+xml"] {
        assert_eq!(
            file_export(image, "file.txt"),
            Some(FileExport::InspectImage)
        );
    }
}

#[test]
fn installers_and_executables_have_no_export_type() {
    for (mime, label) in [
        ("application/vnd.android.package-archive; v=2", "notes.txt"),
        ("text/plain", "package.ApK "),
        ("application/x-mach-binary", "notes.txt"),
        ("application/x-msdos-program", "notes.txt"),
        ("application/x-sh", "notes.txt"),
    ] {
        assert_eq!(file_export(mime, label), None);
    }
}
