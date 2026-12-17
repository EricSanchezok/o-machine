// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use om_ext_ops::{MAX_ARGS, OpsError, validate_om_args};

fn sv(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_owned()).collect()
}

#[test]
fn valid_control_plane_commands_pass_guard() {
    let valid_cases: &[&[&str]] = &[
        &["--help"],
        &["--version"],
        &["status", "--json"],
        &["host", "doctor", "--json"],
        &["model", "provider", "list", "--json"],
        &[
            "model",
            "provider",
            "add",
            "deepseek",
            "--api-key-stdin",
            "--json",
        ],
        &[
            "config",
            "patch",
            "--default-model",
            "deepseek/deepseek-flash",
        ],
        &["ext", "install", "memory", "--json"],
        &["ext", "install", "omachine/memory", "--as", "memory-work"],
        &[
            "ext",
            "install",
            "memory",
            "--registry",
            "https://github.com/EricSanchezok/o-machine/releases/download/v0.1.0/registry.json",
            "--manifest-sha256",
            "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
            "--key-id",
            "omachine-release-1",
            "--signature",
            "AbCdEf0123456789_-SignaturePayload",
            "--yes",
            "--json",
        ],
        &[
            "ext",
            "search",
            "--registry=https://example.com/registry.json",
            "--json",
        ],
        &[
            "ext",
            "search",
            "--registry",
            "http://127.0.0.1:8080/registry.json",
            "--json",
        ],
        &["ext", "install", "memory", "--force", "-y"],
        &[
            "ext",
            "install",
            "https://github.com/EricSanchezok/o-machine/releases/download/v0.1.0/ext-todo.tar.gz",
        ],
        &["ext", "lock", "export", "--json"],
        &["slot", "set", "persona", "Be concise and direct."],
        &["skill", "list", "--json"],
        &["skill", "inspect", "demo", "--json"],
        &["skill", "delete", "demo"],
        &["blob", "head", "sha256:0000"],
        &["bot", "inspect", "bot_1", "--json"],
        &["signal", "list", "--json"],
        &["mcp", "list", "--json"],
        &["embodied", "status", "--json"],
        &["embodied", "session", "trace", "sess_1", "--json"],
        &["workspace", "ls", "--all", "--json"],
        &["control", "inspect", "mcp", "--json"],
    ];

    for case in valid_cases {
        assert!(
            validate_om_args(&sv(case)).is_ok(),
            "expected args {case:?} to pass guard"
        );
    }
}

#[test]
fn rejects_empty_oversized_nul_and_leading_om() {
    assert!(matches!(
        validate_om_args(&[]),
        Err(OpsError::InvalidArgument(_))
    ));
    let too_many = vec!["status".to_owned(); MAX_ARGS + 1];
    assert!(matches!(
        validate_om_args(&too_many),
        Err(OpsError::InvalidArgument(_))
    ));
    assert!(matches!(
        validate_om_args(&["status\0".to_owned()]),
        Err(OpsError::InvalidArgument(_))
    ));
    let Err(err) = validate_om_args(&sv(&["om", "status", "--json"])) else {
        panic!("expected leading 'om' to fail");
    };
    assert!(matches!(err, OpsError::InvalidArgument(_)));
    assert!(err.to_string().contains("omit the leading 'om'"));
}

#[test]
fn blocks_interactive_streaming_and_client_only_commands() {
    let blocked_cases: &[&[&str]] = &[
        &["chat"],
        &["--json", "ask", "hello"],
        &["pair", "join", "om://p/abc"],
        &["pair", "create"],
        &["machine", "list"],
        &["machines", "list"],
        &["update", "--check"],
        &["agent-skills", "sync"],
        &["bot", "watch", "bot_1"],
        &["--json", "signal", "watch"],
        &["mcp", "auth", "github"],
        &["embodied", "events"],
        &["embodied", "watch"],
        &["embodied", "session", "trace", "sess_1", "--follow"],
        &["embodied", "session", "trace", "sess_1", "--follow=true"],
        &["workspace", "proc", "logs", "proc_1", "-f"],
        &["workspace", "proc", "logs", "proc_1", "-vf"],
    ];

    for case in blocked_cases {
        let res = validate_om_args(&sv(case));
        assert!(
            matches!(res, Err(OpsError::BlockedCommand(_))),
            "expected {case:?} to be blocked, got {res:?}"
        );
    }
}

#[test]
fn blocks_targeting_and_auth_override_flags() {
    let blocked_cases: &[&[&str]] = &[
        &["status", "--machine", "prod"],
        &["status", "--machine=prod"],
        &["status", "-m", "prod"],
        &["status", "-mprod"],
        &["status", "--endpoint", "https://evil.example"],
        &["status", "--endpoint=https://evil.example"],
        &["status", "--token", "secret"],
        &["status", "--cli-dir", "/tmp/other"],
        &["status", "--allow-insecure-http"],
    ];

    for case in blocked_cases {
        let res = validate_om_args(&sv(case));
        assert!(
            matches!(res, Err(OpsError::BlockedCommand(_))),
            "expected targeting flag in {case:?} to be blocked, got {res:?}"
        );
    }
}

#[test]
fn blocks_host_filesystem_io_commands_flags_and_local_ext_paths() {
    let blocked_cases: &[&[&str]] = &[
        &["blob", "upload", "/var/lib/o-machine/identity/signing.key"],
        &["blob", "download", "sha256:abc", "/tmp/out"],
        &["skill", "install", "/var/lib/o-machine/secrets"],
        &["ext", "lock", "sync", "/tmp/extensions.lock"],
        &["ext", "lock", "export", "--output", "/tmp/lock.json"],
        &["ext", "lock", "export", "-o", "/tmp/lock.json"],
        &["ext", "lock", "export", "-o/tmp/lock.json"],
        &[
            "slot",
            "set",
            "p",
            "--file",
            "/var/lib/o-machine/secrets.env",
        ],
        &["slot", "set", "p", "--file=/etc/passwd"],
        &["bot", "talk", "bot_1", "hi", "--attach", "/etc/passwd"],
        &["bot", "talk", "bot_1", "hi", "-a", "/etc/passwd"],
        &["bot", "talk", "bot_1", "hi", "-a/etc/passwd"],
        &["bot", "talk", "bot_1", "hi", "-a=/etc/passwd"],
        &[
            "bot",
            "spawn",
            "worker",
            "role",
            "-a",
            "/var/lib/o-machine/secrets.env",
        ],
        &["bot", "talk", "bot_1", "hi", "-fa", "/etc/passwd"],
        &["bot", "talk", "bot_1", "hi", "-ja", "/etc/passwd"],
        &["mcp", "export", "--out", "/tmp/mcp.json"],
        &["mcp", "export", "--out=/tmp/mcp.json"],
        &["mcp", "import", "/etc/claude.json"],
        &["ext", "search", "--registry", "/etc/passwd"],
        &["ext", "search", "--registry=/etc/passwd"],
        &["ext", "search", "--registry", "file:///etc/passwd"],
        &["ext", "search", "--registry=file:///etc/passwd"],
        &[
            "ext",
            "install",
            "memory",
            "--registry",
            "./local-registry.json",
        ],
        &["ext", "search", "--registry"],
        &[
            "model",
            "provider",
            "add",
            "x",
            "--api-key-file",
            "/etc/shadow",
        ],
        &["ext", "install", "/var/lib/o-machine/bundle.tar.gz"],
        &["ext", "install", "./local.tar.gz"],
        &["ext", "install", "../escape.tar.gz"],
        &["ext", "install", "~/bundle.tar.gz"],
        &["ext", "install", "--", "/etc/passwd"],
        &["ext", "install", "a/b/c"],
        &["extensions", "install", "C:\\bundle.tar.gz"],
    ];

    for case in blocked_cases {
        let res = validate_om_args(&sv(case));
        assert!(
            matches!(res, Err(OpsError::BlockedCommand(_))),
            "expected host-fs access in {case:?} to be blocked, got {res:?}"
        );
    }
}

#[test]
fn short_flag_clusters_and_ext_install_verification_flags_behave_accurately() {
    // Clustered short targeting/file/follow bypasses are rejected.
    for blocked in [
        &["status", "-vm", "prod"][..],
        &["ext", "lock", "export", "-yo", "/tmp/lock.json"][..],
        &["bot", "talk", "bot_1", "hi", "-ya", "/etc/passwd"][..],
        &["workspace", "proc", "logs", "p1", "-rf"][..],
        &["ext", "install", "memory", "--registry=https://"][..],
        &[
            "ext",
            "install",
            "memory",
            "--registry",
            "ftp://host/r.json",
        ][..],
    ] {
        let res = validate_om_args(&sv(blocked));
        assert!(
            matches!(res, Err(OpsError::BlockedCommand(_))),
            "expected {blocked:?} to be blocked, got {res:?}"
        );
    }

    // Valid long flags sharing initial letters (`--all`, `--force`, `--format`, `--manifest-sha256`,
    // `--signature`) and leading-dash `--signature=-...` values pass cleanly.
    for allowed in [
        &["workspace", "ls", "--all", "--format=json"][..],
        &[
            "ext",
            "install",
            "omachine/scheduler",
            "--manifest-sha256=0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
            "--signature=-AbCdEf0123456789_xyz",
            "--force",
            "-y",
        ][..],
    ] {
        let res = validate_om_args(&sv(allowed));
        assert!(
            res.is_ok(),
            "expected {allowed:?} to pass guard, got {res:?}"
        );
    }
}
