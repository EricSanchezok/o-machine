// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::ffi::OsString;
use std::io::Read as _;
use std::path::PathBuf;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use flate2::read::ZlibDecoder;
use host::{
    ColorMode, EnvVarSpec, EnvVarStatus, TerminalGraphics, detect_terminal_graphics_from,
    env_status_snapshot_from, format_ttl_short, render_adaptive_terminal_qr, render_env_table,
    render_pairing_qr_block, render_terminal_qr, resolve_home_subdir_from, running_badge,
};

use crate::TestResult;

const SAMPLE_SPECS: &[EnvVarSpec] = &[
    EnvVarSpec {
        name: "OMACHINE_CLI_DIR",
        scope: "client",
        default_hint: "~/.o-machine",
        sensitive: false,
        description: "Root CLI directory",
    },
    EnvVarSpec {
        name: "OMACHINE_TOKEN",
        scope: "auth",
        default_hint: "<unset>",
        sensitive: true,
        description: "Ad-hoc bearer token",
    },
];

#[test]
fn env_helpers_resolve_home_and_redact_sensitive_specs() {
    assert_eq!(
        resolve_home_subdir_from(".o-machine", |k| (k == "HOME")
            .then(|| OsString::from("/Users/eric"))),
        PathBuf::from("/Users/eric/.o-machine")
    );
    assert_eq!(
        resolve_home_subdir_from(".o-machine-server", |k| {
            (k == "USERPROFILE").then(|| OsString::from("C:/Users/eric"))
        }),
        PathBuf::from("C:/Users/eric/.o-machine-server")
    );
    assert_eq!(
        resolve_home_subdir_from(".o-machine", |_| None),
        PathBuf::from(".o-machine")
    );

    let snap = env_status_snapshot_from(SAMPLE_SPECS, |k| match k {
        "OMACHINE_CLI_DIR" => Some("/tmp/cli".to_owned()),
        "OMACHINE_TOKEN" => Some("om_tok_super_secret".to_owned()),
        _ => None,
    });
    assert_eq!(snap[0].1, EnvVarStatus::Set("/tmp/cli".to_owned()));
    assert_eq!(snap[1].1, EnvVarStatus::SetRedacted);

    let table = render_env_table(&snap, ColorMode::Plain);
    assert!(table.contains("[SET]"));
    assert!(!table.contains("om_tok_super_secret"));
}

#[test]
fn terminal_graphics_and_adaptive_png_qr_rendering_are_exact() -> TestResult {
    assert_eq!(
        detect_terminal_graphics_from(true, |k| (k == "TERM_PROGRAM").then(|| "iTerm.app".into())),
        TerminalGraphics::ITerm2
    );
    assert_eq!(
        detect_terminal_graphics_from(true, |k| (k == "TERM_PROGRAM").then(|| "ghostty".into())),
        TerminalGraphics::Kitty
    );
    assert_eq!(
        detect_terminal_graphics_from(true, |k| match k {
            "TERM_PROGRAM" => Some("iTerm.app".into()),
            "TMUX" => Some("/tmp/tmux".into()),
            _ => None,
        }),
        TerminalGraphics::UnicodeFallback
    );
    assert_eq!(
        detect_terminal_graphics_from(false, |k| (k == "TERM_PROGRAM").then(|| "iTerm.app".into())),
        TerminalGraphics::UnicodeFallback
    );
    assert_eq!(
        detect_terminal_graphics_from(true, |k| match k {
            "TERM_PROGRAM" => Some("iTerm.app".into()),
            "NO_COLOR" => Some("1".into()),
            _ => None,
        }),
        TerminalGraphics::UnicodeFallback
    );

    let sample_uri = "om://p/Ack9xPlYfP9yfP02cbdR3aBLSNvv9e_mgGn5LHdm2QxtAaI_ZQt8ARBhWxm2MvuNqzMPZCbSVZqCAQEOMTI3LjAuMC4xOjgwODA";
    let half_block = render_terminal_qr(sample_uri)?;
    assert!(half_block.lines().count() <= 22);

    let iterm = render_adaptive_terminal_qr(sample_uri, TerminalGraphics::ITerm2, "  ")?;
    assert!(iterm.starts_with("  \x1b]1337;File="));
    let b64_png = iterm
        .split_once("inline=1:")
        .and_then(|(_, rest)| rest.strip_suffix('\x07'))
        .ok_or("missing iTerm2 inline PNG payload")?;
    let png = BASE64_STANDARD.decode(b64_png)?;
    assert_eq!(&png[0..8], b"\x89PNG\r\n\x1a\n");
    assert_eq!(&png[12..16], b"IHDR");
    let png_w = u32::from_be_bytes([png[16], png[17], png[18], png[19]]);
    let png_h = u32::from_be_bytes([png[20], png[21], png[22], png[23]]);
    assert_eq!(png_w, png_h);
    assert_eq!(&png[37..41], b"IDAT");
    let idat_len = usize::try_from(u32::from_be_bytes([png[33], png[34], png[35], png[36]]))?;
    let mut decoder = ZlibDecoder::new(&png[41..41 + idat_len]);
    let mut raw_pixels = Vec::new();
    decoder.read_to_end(&mut raw_pixels)?;
    assert_eq!(
        raw_pixels.len(),
        (usize::try_from(png_w)? + 1) * usize::try_from(png_h)?
    );

    let kitty = render_adaptive_terminal_qr(sample_uri, TerminalGraphics::Kitty, "  ")?;
    assert!(kitty.starts_with("  \x1b_Ga=T,f=100,t=d,q=2,m="));
    assert!(kitty.ends_with("\x1b\\"));

    let block = render_pairing_qr_block(
        "Pair new device",
        300_000,
        sample_uri,
        ColorMode::Plain,
        TerminalGraphics::UnicodeFallback,
    );
    assert!(block.contains("Pair new device"));
    assert!(block.contains("expires in 5m"));
    assert!(block.contains(sample_uri));

    assert_eq!(format_ttl_short(300_000), "5m");
    assert_eq!(format_ttl_short(7_200_000), "2h");
    assert_eq!(format_ttl_short(90_000), "90s");
    assert_eq!(
        running_badge("Running", "Press Ctrl+C to stop", ColorMode::Plain),
        "[running] Press Ctrl+C to stop"
    );
    assert_eq!(ColorMode::resolve(true, false), ColorMode::Enabled);
    assert_eq!(ColorMode::resolve(true, true), ColorMode::Plain);
    assert_eq!(ColorMode::resolve(false, false), ColorMode::Plain);
    Ok(())
}
