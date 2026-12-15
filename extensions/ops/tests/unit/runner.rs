// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::collections::BTreeMap;
use std::fs;
use std::time::Duration;

use om_ext_ops::{
    OmExecOutput, OmExecRequest, OmRunner, OmRunnerConfig, OpsError,
    collect_companion_search_paths, project_capability_output, redact_secret, truncate_head_tail,
};
use sdk::CancelToken;
use tempfile::tempdir;
use zeroize::Zeroizing;

use crate::TestResult;

#[test]
fn output_projection_redaction_and_truncation_are_clean() {
    let redacted = redact_secret("token=sec-12345 ok", "sec-12345");
    assert_eq!(redacted, "token=[REDACTED] ok");

    let long = "a".repeat(200) + "中".repeat(100).as_str() + "z".repeat(200).as_str();
    let (cut, omitted) = truncate_head_tail(&long, 180);
    assert!(omitted > 0);
    assert!(cut.contains("[omitted "));
    assert!(cut.starts_with("aaaa"));
    assert!(cut.ends_with("zzzz"));

    let ok_out = project_capability_output(&OmExecOutput {
        exit_code: 0,
        elapsed_ms: 42,
        stdout: "{\"ok\":true}\n".to_owned(),
        stderr: String::new(),
        truncated_bytes: 0,
    });
    assert!(!ok_out.is_error);
    let ok_text = ok_out.parts[0].as_text().unwrap_or("");
    assert!(ok_text.starts_with("exit_code=0 elapsed_ms=42\n--- stdout ---\n{\"ok\":true}"));
    assert!(!ok_text.contains("--- stderr ---"));

    let err_out = project_capability_output(&OmExecOutput {
        exit_code: 2,
        elapsed_ms: 15,
        stdout: String::new(),
        stderr: "unknown flag\n".to_owned(),
        truncated_bytes: 0,
    });
    assert!(err_out.is_error);
    let err_text = err_out.parts[0].as_text().unwrap_or("");
    assert!(err_text.starts_with("[command_failed] exit_code=2 elapsed_ms=15"));
    assert!(err_text.contains("unknown flag"));
}

#[test]
fn companion_search_paths_include_om_parent_and_installed_extension_bins() -> TestResult {
    let tmp = tempdir()?;
    let om_bin = tmp.path().join("bin").join("om");
    let ext_root = tmp.path().join("extensions");
    let mcp_bin = ext_root.join("mcp").join("bundle").join("bin");
    let mem_bin = ext_root.join("memory").join("bundle").join("bin");
    fs::create_dir_all(&mcp_bin)?;
    fs::create_dir_all(&mem_bin)?;
    fs::create_dir_all(ext_root.join("empty-ext"))?;

    let paths = collect_companion_search_paths(&om_bin, Some(&ext_root));
    assert_eq!(paths, vec![tmp.path().join("bin"), mcp_bin, mem_bin]);
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn runner_isolates_env_pipes_stdin_redacts_token_and_enforces_timeout() -> TestResult {
    use std::os::unix::fs::PermissionsExt as _;

    let tmp = tempdir()?;
    let fake_om = tmp.path().join("om");
    fs::write(
        &fake_om,
        "#!/bin/sh\n\
         if [ \"$1\" = \"sleep\" ]; then /bin/sleep 5; exit 0; fi\n\
         IFS= read -r stdin_val || true\n\
         printf 'args=%s|ep=%s|tok=%s|ext_tok=%s|stdin=%s|cwd=%s\\n' \"$*\" \"$OMACHINE_ENDPOINT\" \"$OMACHINE_TOKEN\" \"${OMACHINE_EXT_TOKEN:-}\" \"$stdin_val\" \"$(pwd)\"\n",
    )?;
    fs::set_permissions(&fake_om, fs::Permissions::from_mode(0o755))?;

    let cli_dir = tmp.path().join("cli-home");
    let secret_token = "tok-control-secret-xyz";
    let runner = OmRunner::new(OmRunnerConfig {
        om_bin: fake_om,
        endpoint: "http://127.0.0.1:8080".to_owned(),
        control_token: Zeroizing::new(secret_token.to_owned()),
        cli_dir: cli_dir.clone(),
        extensions_dir: None,
        allow_insecure_http: true,
        baseline_env: BTreeMap::new(),
    })?;

    let cancel = CancelToken::new();
    let out = runner
        .execute(
            &OmExecRequest {
                args: vec!["status".to_owned(), "--json".to_owned()],
                stdin: Some("my-api-key".to_owned()),
                timeout_secs: Some(5),
            },
            &cancel,
        )
        .await?;
    assert!(!out.is_error);
    let text = out.parts[0].as_text().unwrap_or("");
    assert!(text.contains("args=status --json"));
    assert!(text.contains("ep=http://127.0.0.1:8080"));
    assert!(
        text.contains("tok=[REDACTED]"),
        "control token must be redacted: {text}"
    );
    assert!(!text.contains(secret_token));
    assert!(text.contains("ext_tok=|"));
    assert!(text.contains("stdin=my-api-key"));
    assert!(text.contains(&cli_dir.canonicalize()?.display().to_string()));

    let timeout_res = runner
        .run_subprocess(
            &["sleep".to_owned()],
            None,
            Duration::from_millis(200),
            &cancel,
        )
        .await;
    assert!(matches!(timeout_res, Err(OpsError::Timeout(_))));
    Ok(())
}
