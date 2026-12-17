// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Validates that all Homie desktop bundle and OS system tray icons are present, properly encoded,
//! and adhere to macOS monochrome template invariants.

use std::fs;
use std::path::{Path, PathBuf};

use crate::TestResult;

fn icons_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("icons")
}

#[test]
fn desktop_bundle_icons_have_valid_headers_and_dimensions() -> TestResult {
    let dir = icons_dir();

    let icns = fs::read(dir.join("icon.icns"))?;
    assert!(
        icns.starts_with(b"icns"),
        "icon.icns must start with 'icns' header"
    );

    let ico = fs::read(dir.join("icon.ico"))?;
    assert!(
        ico.starts_with(&[0x00, 0x00, 0x01, 0x00]),
        "icon.ico must start with ICO header"
    );

    for (name, expected_w, expected_h) in [
        ("32x32.png", 32, 32),
        ("128x128.png", 128, 128),
        ("128x128@2x.png", 256, 256),
        ("icon.png", 512, 512),
        ("tray-color.png", 64, 64),
    ] {
        let img = image::open(dir.join(name))?;
        assert_eq!(
            (img.width(), img.height()),
            (expected_w, expected_h),
            "{name} has unexpected dimensions"
        );
    }

    Ok(())
}

#[test]
fn macos_tray_template_is_44px_pure_black_monochrome_rgba() -> TestResult {
    let img = image::open(icons_dir().join("tray-template.png"))?.to_rgba8();
    assert_eq!(
        (img.width(), img.height()),
        (44, 44),
        "tray-template.png must be 44x44 (@2x for 22pt macOS MAX_ICON_HEIGHT)"
    );

    let mut visible_pixels = 0usize;
    for pixel in img.pixels() {
        let [r, g, b, a] = pixel.0;
        if a > 0 {
            visible_pixels += 1;
            assert_eq!(
                (r, g, b),
                (0, 0, 0),
                "macOS template tray icon must use pure black RGB so NSImage tinting is clean"
            );
        }
    }
    assert!(
        visible_pixels > 200,
        "tray-template.png unexpectedly contains too few visible pixels ({visible_pixels})"
    );
    Ok(())
}
