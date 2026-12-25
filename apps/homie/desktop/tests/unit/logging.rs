// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::io::Write as _;

use o_machine_homie_desktop::logging::{
    LOG_FILE_PREFIX, RedactingWriter, build_rolling_file_writer, redact_log_line,
};
use tempfile::TempDir;

use crate::TestResult;

#[test]
fn redact_log_line_scrubs_bearer_tickets_oauth_params_and_om_tokens() {
    let input = concat!(
        "req Authorization: Bearer secret_jwt_token_123 ",
        "url=https://oms.local/v1/blobs/sha256:abc?ticket=tkt_999&keep=yes ",
        "local=om-blob://localhost/v1/blobs/sha256:abc?handle=local_handle_878 ",
        "cb=http://127.0.0.1:41234/cb?code=pkce_secret&state=st_777 ",
        "alt=https://x.test/?access_token=at_111&token=tok_222 ",
        "raw=omt_live_token_abc omp_pair_ticket_xyz uri=om://p/AQIDsecretPayload99 code=om_pair_secretCode88 ",
        "machine=om1_z3ui6zrygh5nkjflwzsdejvbkdcx5rjrfo36ojx3iztumf5okmda safe=/Users/demo/notes.md"
    );
    let scrubbed = redact_log_line(input);

    for secret in [
        "secret_jwt_token_123",
        "tkt_999",
        "local_handle_878",
        "pkce_secret",
        "st_777",
        "at_111",
        "tok_222",
        "omt_live_token_abc",
        "omp_pair_ticket_xyz",
        "AQIDsecretPayload99",
        "secretCode88",
    ] {
        assert!(
            !scrubbed.contains(secret),
            "secret '{secret}' leaked into scrubbed log: {scrubbed}"
        );
    }

    assert!(scrubbed.contains("Bearer [REDACTED]"));
    assert!(scrubbed.contains("?ticket=[REDACTED]&keep=yes"));
    assert!(scrubbed.contains("?code=[REDACTED]&state=[REDACTED]"));
    assert!(scrubbed.contains("access_token=[REDACTED]&token=[REDACTED]"));
    assert!(scrubbed.contains("machine=om1_z3ui6zrygh5nkjflwzsdejvbkdcx5rjrfo36ojx3iztumf5okmda"));
    assert!(scrubbed.contains("safe=/Users/demo/notes.md"));
}

#[test]
fn redacting_writer_handles_chunk_boundaries_and_flushes_on_drop() -> TestResult {
    let mut output = Vec::new();
    {
        let mut writer = RedactingWriter::new(&mut output);
        writer.write_all(b"line1 Authorization: Bear")?;
        writer.write_all(b"er super_secret_987\n")?;
        writer.write_all(b"trailing url=https://oms.local/blob?ticket=split_")?;
        writer.write_all(b"ticket_value")?;
    }
    let text = String::from_utf8(output)?;
    assert!(!text.contains("super_secret_987"));
    assert!(!text.contains("split_ticket_value"));
    assert!(text.contains("Bearer [REDACTED]\n"));
    assert!(text.contains("?ticket=[REDACTED]"));
    Ok(())
}

#[test]
fn rolling_file_writer_creates_secure_dir_and_writes_redacted_daily_log() -> TestResult {
    let dir = TempDir::new()?;
    let logs_dir = dir.path().join("logs");
    let (mut writer, guard) = build_rolling_file_writer(&logs_dir)?;
    writeln!(
        writer,
        "boot ok url=https://oms.local/v1/blobs/b1?ticket=never_on_disk Bearer raw_secret_xyz"
    )?;
    writer.flush()?;
    drop(guard);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(&logs_dir)?.permissions().mode() & 0o777;
        assert_eq!(mode, 0o700, "logs_dir must enforce 0700 permissions");
    }

    let mut log_files = Vec::new();
    for entry in std::fs::read_dir(&logs_dir)? {
        let path = entry?.path();
        if let Some(name) = path.file_name().and_then(|n| n.to_str())
            && name.starts_with(LOG_FILE_PREFIX)
            && path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("log"))
        {
            log_files.push(path);
        }
    }
    log_files.sort();
    assert!(
        (1..=2).contains(&log_files.len()),
        "expected 1 (or 2 across UTC midnight rollover) daily rolling log file, got {}",
        log_files.len()
    );

    let mut contents = String::new();
    for path in &log_files {
        contents.push_str(&std::fs::read_to_string(path)?);
    }
    assert!(contents.contains("boot ok"));
    assert!(!contents.contains("never_on_disk"));
    assert!(!contents.contains("raw_secret_xyz"));
    assert!(contents.contains("?ticket=[REDACTED]"));
    assert!(contents.contains("Bearer [REDACTED]"));
    Ok(())
}

#[test]
fn redact_log_line_scrubs_quoted_json_userinfo_basic_and_preserves_benign_fields() {
    let input = concat!(
        r#"tracing token="quoted_secret_1" ticket='single_q_2' "#,
        r#"json={"access_token":"at_json_3","refresh_token":"rt_json_4","api_key":"sk_json_5"} "#,
        r#"auth=Authorization: Basic dXNlcjpwYXNz header=Authorization: Bearer "quoted_jwt_6" "#,
        r#"html=https://oms.local/b?a=1&amp;ticket=html_tkt_7 "#,
        r#"userinfo=https://alice:hunter2@oms.local/v1/blobs "#,
        r#"slash_code=https://127.0.0.1/cb?code=abc/def&state=xyz/123 "#,
        r#"benign code=404 state="idle" ok=true"#
    );
    let scrubbed = redact_log_line(input);

    for secret in [
        "quoted_secret_1",
        "single_q_2",
        "at_json_3",
        "rt_json_4",
        "sk_json_5",
        "dXNlcjpwYXNz",
        "quoted_jwt_6",
        "html_tkt_7",
        "hunter2",
        "abc/def",
        "xyz/123",
    ] {
        assert!(
            !scrubbed.contains(secret),
            "secret '{secret}' leaked into scrubbed log: {scrubbed}"
        );
    }

    assert!(scrubbed.contains(r#"token="[REDACTED]""#));
    assert!(scrubbed.contains("ticket='[REDACTED]'"));
    assert!(scrubbed.contains(r#""access_token":"[REDACTED]""#));
    assert!(scrubbed.contains("https://alice:[REDACTED]@oms.local/v1/blobs"));
    assert!(scrubbed.contains(r#"benign code=404 state="idle" ok=true"#));
}

#[test]
fn redacting_writer_does_not_leak_tokens_across_explicit_flush() -> TestResult {
    let mut output = Vec::new();
    {
        let mut writer = RedactingWriter::new(&mut output);
        writer.write_all(b"Authorization: Bear")?;
        writer.flush()?;
        writer.write_all(b"er split_across_flush_999\n")?;
        writer.flush()?;
    }
    let text = String::from_utf8(output)?;
    assert!(!text.contains("split_across_flush_999"));
    assert_eq!(text, "Authorization: Bearer [REDACTED]\n");
    Ok(())
}
