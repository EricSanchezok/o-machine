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
    env_status_snapshot_from, error_badge, format_ttl_short, muted, render_adaptive_terminal_qr,
    render_env_table, render_env_table_for_width, render_kv_borderless, render_kv_table_for_width,
    render_pairing_qr_block, render_table_for_width, resolve_home_subdir_from,
    resolve_terminal_width, running_badge, success_badge, warning_badge,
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
        detect_terminal_graphics_from(true, |k| (k == "TERM").then(|| "xterm-kitty".into())),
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
    let half_block =
        render_adaptive_terminal_qr(sample_uri, TerminalGraphics::UnicodeFallback, "")?;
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

fn strip_ansi(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' && chars.peek() == Some(&'[') {
            chars.next();
            for seq in chars.by_ref() {
                if seq.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            out.push(ch);
        }
    }
    out
}

fn assert_lines_fit(rendered: &str, max_width: u16) {
    let limit = usize::from(max_width);
    for (idx, line) in rendered.lines().enumerate() {
        let visible = strip_ansi(line).chars().count();
        assert!(
            visible <= limit,
            "line {idx} exceeded {limit} cols ({visible}): `{}`\nfull output:\n{rendered}",
            strip_ansi(line)
        );
    }
}

#[test]
fn responsive_token_table_switches_to_flush_stacked_cards_on_split_panes() {
    let token_headers = &["Token ID", "Source", "Label", "Planes", "Kind"];
    let token_rows = vec![
        vec![
            "dev_pair_kbzTML6UkUsiBRbW".to_owned(),
            "cli:eric-macbook-pro-des".to_owned(),
            "Eric-MacBook-Pro-DES".to_owned(),
            "data,control,capability".to_owned(),
            "persisted".to_owned(),
        ],
        vec![
            "dev_pair_short123".to_owned(),
            "cli:iphone".to_owned(),
            "iPhone".to_owned(),
            "data".to_owned(),
            "persisted".to_owned(),
        ],
    ];

    // Split panes (50, 64, 80 cols) automatically switch to stacked rounded KV cards with
    // uniform right edges and zero 1-char vertical column collapse or border overflow.
    for width in [50_u16, 64, 80] {
        let rendered = render_table_for_width(
            token_headers,
            &token_rows,
            &[4, 0, 1, 3],
            ColorMode::Enabled,
            Some(width),
        );
        assert_lines_fit(&rendered, width);
        assert!(
            !rendered.contains("│ L │"),
            "must never crush header into 1-char vertical letters at {width} cols:\n{rendered}"
        );
        // Stacked cards produce one rounded top border per row, all sharing exact flush width.
        let top_borders: Vec<usize> = rendered
            .lines()
            .filter(|l| l.starts_with('╭'))
            .map(|l| strip_ansi(l).chars().count())
            .collect();
        assert_eq!(
            top_borders.len(),
            2,
            "expected 2 stacked cards at {width} cols"
        );
        assert_eq!(
            top_borders[0], top_borders[1],
            "cards must share flush right border"
        );
        // Every full identifier stays intact on a single line at 64+ cols.
        if width >= 64 {
            assert!(rendered.contains("dev_pair_kbzTML6UkUsiBRbW"));
            assert!(rendered.contains("cli:eric-macbook-pro-des"));
            assert!(rendered.contains("Eric-MacBook-Pro-DES"));
            assert!(rendered.contains("data,control,capability"));
        }
    }

    // Medium (100 cols) and wide (130 cols) stay horizontal and never overflow.
    for width in [100_u16, 130] {
        let rendered = render_table_for_width(
            token_headers,
            &token_rows,
            &[4, 0, 1, 3],
            ColorMode::Enabled,
            Some(width),
        );
        assert_lines_fit(&rendered, width);
        let top_borders = rendered.lines().filter(|l| l.starts_with('╭')).count();
        assert_eq!(
            top_borders, 1,
            "expected horizontal table at {width} cols:\n{rendered}"
        );
    }

    // Plain mode always remains flat unbordered regardless of width.
    let plain = render_table_for_width(
        token_headers,
        &token_rows,
        &[4, 0, 1, 3],
        ColorMode::Plain,
        Some(50),
    );
    assert!(!plain.contains('╭'));
    assert!(plain.contains("dev_pair_kbzTML6UkUsiBRbW"));
    assert!(plain.contains("Eric-MacBook-Pro-DES"));
}

#[test]
fn responsive_compact_and_env_tables_preserve_readability_at_64_cols() {
    // Long compact-column tables like `om model list` remain horizontal even at 64 cols.
    let model_rows = vec![vec![
        "anthropic/claude-3-5-sonnet-20241022".to_owned(),
        "anthropic".to_owned(),
        "200k".to_owned(),
        "8k".to_owned(),
    ]];
    let models_64 = render_table_for_width(
        &["Model ID", "Vendor", "Context", "Max Out"],
        &model_rows,
        &[2, 3, 1],
        ColorMode::Enabled,
        Some(64),
    );
    assert_lines_fit(&models_64, 64);
    assert_eq!(models_64.lines().filter(|l| l.starts_with('╭')).count(), 1);

    // `render_env_table` with long variable names never overflows or crushes Description at 64 cols.
    let long_env_specs: &[EnvVarSpec] = &[EnvVarSpec {
        name: "OMACHINE_CAPABILITY_IDLE_TIMEOUT_MS",
        scope: "kernel",
        default_hint: "120000",
        sensitive: false,
        description: "Sliding idle watchdog timeout for remote capability calls",
    }];
    let env_snap = env_status_snapshot_from(long_env_specs, |_| None);
    let env_64 = render_env_table_for_width(&env_snap, ColorMode::Enabled, Some(64));
    assert_lines_fit(&env_64, 64);
    assert!(!env_64.contains("│ D │"));
}

#[test]
fn kv_tables_and_borderless_blocks_respect_narrow_width_bounds() {
    let rows = vec![
        (
            "Default Model",
            "minimax-cn/MiniMax-M2.5 (✓ verified)".to_owned(),
        ),
        (
            "Capability Idle Timeout",
            "120000 ms (sliding watchdog)".to_owned(),
        ),
        ("Home Dir", "/Users/eric/.o-machine-server".to_owned()),
    ];

    // Ultra-narrow 40-col pane gracefully wraps long keys without overflowing borders.
    let kv_40 = render_kv_table_for_width(&rows, ColorMode::Enabled, Some(40));
    assert_lines_fit(&kv_40, 40);
    assert!(kv_40.contains('╭'));

    // Borderless KV for `cliclack::note` omits all box-drawing characters and fits inset width.
    let borderless_56 = render_kv_borderless(&rows, ColorMode::Enabled, Some(56));
    assert_lines_fit(&borderless_56, 56);
    assert!(!borderless_56.contains('╭'));
    assert!(!borderless_56.contains('│'));
    assert!(borderless_56.contains("Default Model"));

    let borderless_plain = render_kv_borderless(&rows, ColorMode::Plain, Some(56));
    assert_lines_fit(&borderless_plain, 56);
    assert!(borderless_plain.contains("Default Model:"));
    assert!(!borderless_plain.contains('\x1b'));
}

#[test]
fn ansi_styled_cells_preserve_flush_column_alignment() {
    let mode = ColorMode::Enabled;
    let rows = vec![
        vec![
            success_badge("PASS", mode),
            "layout_permissions".to_owned(),
            "all existing layout directories are real directories with 0700 permissions".to_owned(),
        ],
        vec![
            warning_badge("WARN", mode),
            "config".to_owned(),
            "valid with 1 preflight warning(s) (backend=sqlite_fs, providers=0)".to_owned(),
        ],
        vec![
            error_badge("FAIL", mode),
            "vault_key".to_owned(),
            muted("missing key file", mode),
        ],
    ];

    let rendered = render_table_for_width(
        &["Status", "Check", "Summary"],
        &rows,
        &[0, 1],
        mode,
        Some(120),
    );
    assert_lines_fit(&rendered, 120);

    let stripped: Vec<String> = rendered.lines().map(strip_ansi).collect();
    let expected_width = stripped[0].chars().count();
    for (idx, line) in stripped.iter().enumerate() {
        assert_eq!(
            line.chars().count(),
            expected_width,
            "line {idx} right border misaligned (ANSI bytes leaked into width?):\n{}",
            stripped.join("\n")
        );
    }

    // Header and every data row must share exact `│` separator column positions, and the
    // Status column must stay compact (~6 visible cols, never inflated to ~46 raw ANSI bytes).
    let pipe_cols = |line: &str| -> Vec<usize> {
        line.chars()
            .enumerate()
            .filter_map(|(i, c)| matches!(c, '│' | '┆').then_some(i))
            .collect()
    };
    let header_pipes = pipe_cols(&stripped[1]);
    assert_eq!(header_pipes.len(), 4, "expected 4 vertical borders");
    assert!(
        header_pipes[1] <= 12,
        "Status column inflated by invisible ANSI codes (second pipe at col {}):\n{}",
        header_pipes[1],
        stripped.join("\n")
    );
    for line in stripped.iter().filter(|l| l.starts_with('│')) {
        assert_eq!(
            pipe_cols(line),
            header_pipes,
            "data row pipe positions drifted from header:\n{}",
            stripped.join("\n")
        );
    }

    // Styled values inside KV cards must also keep every line flush.
    let kv = render_kv_table_for_width(
        &[
            ("Health", success_badge("PASS", mode)),
            ("Providers", warning_badge("0 configured", mode)),
        ],
        mode,
        Some(80),
    );
    let kv_stripped: Vec<String> = kv.lines().map(strip_ansi).collect();
    let kv_width = kv_stripped[0].chars().count();
    for line in &kv_stripped {
        assert_eq!(
            line.chars().count(),
            kv_width,
            "KV table line misaligned:\n{}",
            kv_stripped.join("\n")
        );
    }
}

#[test]
fn resolve_terminal_width_ignores_zero_and_tiny_pseudo_tty_widths() {
    assert_eq!(resolve_terminal_width(Some(120), Some("80")), Some(120));
    assert_eq!(resolve_terminal_width(Some(0), Some("100")), Some(100));
    assert_eq!(resolve_terminal_width(Some(8), Some("96")), Some(96));
    assert_eq!(resolve_terminal_width(Some(0), None), None);
    assert_eq!(resolve_terminal_width(Some(0), Some("0")), None);
    assert_eq!(resolve_terminal_width(Some(0), Some("not-a-num")), None);
    assert_eq!(resolve_terminal_width(None, Some("132")), Some(132));
}
