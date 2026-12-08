// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Interactive `cliclack` credential vault wizard and safe non-interactive stdin secret ingestion
//! for `om browser credential set`.
//!
//! Security invariants:
//! - On interactive TTYs (when `--password-stdin` is not set), passwords and RFC 6238 TOTP secrets
//!   are ALWAYS collected with `cliclack::password(...).mask('•')` — never echoed in plaintext.
//! - On non-TTY streams or when `--password-stdin` is passed, never opens interactive prompts or
//!   hangs; missing required flags fail closed immediately with `BrowserError::InvalidArgument`.
//! - Transient password/TOTP buffers are zeroized on cancellation or early return.

use std::io::{self, BufRead as _};

use host::theme::{ColorMode, is_interactive_tty, render_header};
use zeroize::Zeroize as _;

use crate::cli::CredentialSetArgs;
use crate::contract::{
    BrowserError, CredentialSetRequest, CredentialSummary, Result, validate_domain_pattern,
    validate_identifier, validate_totp_base32,
};

/// Result of collecting a credential payload via either stdin piping or interactive `cliclack`.
pub enum CredentialCollectOutcome {
    /// Ready to submit to `browser.credential.set`.
    Ready {
        request: CredentialSetRequest,
        /// `true` when an interactive `cliclack` session was opened and should finish via `outro`.
        used_wizard: bool,
    },
    /// User cancelled an interactive prompt cleanly with `Ctrl-C` / `Esc`.
    Cancelled,
}

/// Collects a [`CredentialSetRequest`] using scripted stdin (`--password-stdin` / non-TTY) or
/// the interactive `cliclack` wizard (TTY without `--password-stdin`).
pub fn collect_credential_request(
    args: CredentialSetArgs,
    mode: ColorMode,
) -> Result<CredentialCollectOutcome> {
    if args.password_stdin || !is_interactive_tty() {
        let request = collect_from_stdin(args)?;
        return Ok(CredentialCollectOutcome::Ready {
            request,
            used_wizard: false,
        });
    }
    collect_interactive(args, mode)
}

/// Closes an active interactive `cliclack` wizard session with a redacted summary.
pub fn finish_credential_wizard(summary: &CredentialSummary) {
    let totp = if summary.has_totp {
        " · 2FA TOTP enabled"
    } else {
        ""
    };
    let _ = cliclack::outro(format!(
        "Stored credential '{}' (domains: {}{totp}).",
        summary.id,
        summary.domains.join(", ")
    ));
}

/// Closes an active interactive `cliclack` wizard session after a server/transport failure.
pub fn fail_credential_wizard(err: &BrowserError) {
    let _ = cliclack::outro_cancel(format!("Failed to save credential: {err}"));
}

/// Parses and validates a comma-separated list of credential domain patterns.
pub fn parse_domain_list(raw: &str) -> Result<Vec<String>> {
    let mut domains = Vec::new();
    for item in raw.split(',') {
        let trimmed = item.trim();
        if trimmed.is_empty() {
            continue;
        }
        let validated = validate_domain_pattern(trimmed)?;
        if !domains.contains(&validated) {
            domains.push(validated);
        }
    }
    if domains.is_empty() {
        return Err(BrowserError::InvalidArgument(
            "at least one HTTPS domain pattern is required (e.g. github.com, *.github.com)"
                .to_owned(),
        ));
    }
    Ok(domains)
}

fn collect_from_stdin(args: CredentialSetArgs) -> Result<CredentialSetRequest> {
    let id = args.id.ok_or_else(|| {
        BrowserError::InvalidArgument(
            "credential <id> is required in non-interactive / --password-stdin mode".to_owned(),
        )
    })?;
    validate_identifier(&id, "credential")?;

    let domains = validate_flag_domains(&args.domains)?;
    let username = args
        .username
        .map(|u| u.trim().to_owned())
        .filter(|u| !u.is_empty())
        .ok_or_else(|| {
            BrowserError::InvalidArgument(
                "--username <user> is required in non-interactive / --password-stdin mode"
                    .to_owned(),
            )
        })?;

    let stdin = io::stdin();
    let mut reader = stdin.lock();

    let mut raw_password = String::new();
    reader.read_line(&mut raw_password)?;
    let password = raw_password.trim_end_matches(['\r', '\n']).to_owned();
    raw_password.zeroize();
    if password.is_empty() {
        return Err(BrowserError::InvalidArgument(
            "password read from stdin must not be empty".to_owned(),
        ));
    }

    let totp_secret = if args.with_totp {
        let mut raw_totp = String::new();
        reader.read_line(&mut raw_totp)?;
        let trimmed = raw_totp.trim().to_owned();
        raw_totp.zeroize();
        if trimmed.is_empty() {
            None
        } else {
            validate_totp_base32(&trimmed)?;
            Some(trimmed)
        }
    } else {
        None
    };

    Ok(CredentialSetRequest {
        id,
        domains,
        username,
        password,
        totp_secret,
    })
}

fn collect_interactive(
    args: CredentialSetArgs,
    mode: ColorMode,
) -> Result<CredentialCollectOutcome> {
    println!();
    if handle_wizard_io(cliclack::intro(render_header(
        "Browser Credential Vault",
        mode,
    )))?
    .is_none()
    {
        return Ok(CredentialCollectOutcome::Cancelled);
    }

    let Some(id) = prompt_credential_id(args.id)? else {
        cancel_wizard();
        return Ok(CredentialCollectOutcome::Cancelled);
    };
    let Some(domains) = prompt_domains(&args.domains)? else {
        cancel_wizard();
        return Ok(CredentialCollectOutcome::Cancelled);
    };
    let Some(username) = prompt_username(args.username)? else {
        cancel_wizard();
        return Ok(CredentialCollectOutcome::Cancelled);
    };
    let Some(mut password) = prompt_password()? else {
        cancel_wizard();
        return Ok(CredentialCollectOutcome::Cancelled);
    };
    let totp_secret = match prompt_optional_totp(args.with_totp)? {
        TotpPromptOutcome::Provided(secret) => Some(secret),
        TotpPromptOutcome::Skipped => None,
        TotpPromptOutcome::Cancelled => {
            password.zeroize();
            cancel_wizard();
            return Ok(CredentialCollectOutcome::Cancelled);
        }
    };

    Ok(CredentialCollectOutcome::Ready {
        request: CredentialSetRequest {
            id,
            domains,
            username,
            password,
            totp_secret,
        },
        used_wizard: true,
    })
}

fn prompt_credential_id(provided: Option<String>) -> Result<Option<String>> {
    if let Some(id) = provided {
        validate_identifier(&id, "credential")?;
        let _ = cliclack::log::info(format!("Handle: {id}"));
        return Ok(Some(id));
    }
    let val = handle_wizard_io(
        cliclack::input("Credential handle ID")
            .placeholder("github_work")
            .validate(|input: &String| {
                validate_identifier(input.trim(), "credential").map_err(|err| err.to_string())
            })
            .interact::<String>(),
    )?;
    Ok(val.map(|v| v.trim().to_owned()))
}

fn prompt_domains(provided: &[String]) -> Result<Option<Vec<String>>> {
    if !provided.is_empty() {
        let validated = validate_flag_domains(provided)?;
        let _ = cliclack::log::info(format!("Domains: {}", validated.join(", ")));
        return Ok(Some(validated));
    }
    let Some(raw) = handle_wizard_io(
        cliclack::input("Allowed HTTPS domain(s) (comma-separated)")
            .placeholder("github.com, *.github.com")
            .validate(|input: &String| {
                parse_domain_list(input)
                    .map(|_| ())
                    .map_err(|err| err.to_string())
            })
            .interact::<String>(),
    )?
    else {
        return Ok(None);
    };
    Ok(Some(parse_domain_list(&raw)?))
}

fn prompt_username(provided: Option<String>) -> Result<Option<String>> {
    if let Some(user) = provided
        .map(|u| u.trim().to_owned())
        .filter(|u| !u.is_empty())
    {
        let _ = cliclack::log::info(format!("Username: {user}"));
        return Ok(Some(user));
    }
    let val = handle_wizard_io(
        cliclack::input("Username or email")
            .placeholder("alice@example.com")
            .validate(|input: &String| {
                if input.trim().is_empty() {
                    Err("Username must not be empty.".to_owned())
                } else {
                    Ok(())
                }
            })
            .interact::<String>(),
    )?;
    Ok(val.map(|v| v.trim().to_owned()))
}

fn prompt_password() -> Result<Option<String>> {
    handle_wizard_io(
        cliclack::password("Password")
            .mask('•')
            .validate(|input: &String| {
                if input.is_empty() {
                    Err("Password must not be empty.".to_owned())
                } else {
                    Ok(())
                }
            })
            .interact(),
    )
}

enum TotpPromptOutcome {
    Provided(String),
    Skipped,
    Cancelled,
}

fn prompt_optional_totp(force_prompt: bool) -> Result<TotpPromptOutcome> {
    let want_totp = if force_prompt {
        true
    } else {
        let Some(answer) = handle_wizard_io(
            cliclack::confirm("Attach an RFC 6238 2FA TOTP secret?")
                .initial_value(false)
                .interact(),
        )?
        else {
            return Ok(TotpPromptOutcome::Cancelled);
        };
        answer
    };
    if !want_totp {
        return Ok(TotpPromptOutcome::Skipped);
    }
    let Some(raw) = handle_wizard_io(
        cliclack::password("TOTP Base32 secret (leave blank to skip)")
            .mask('•')
            .allow_empty()
            .validate(|input: &String| {
                let trimmed = input.trim();
                if trimmed.is_empty() {
                    return Ok(());
                }
                validate_totp_base32(trimmed).map_err(|err| err.to_string())
            })
            .interact(),
    )?
    else {
        return Ok(TotpPromptOutcome::Cancelled);
    };
    let trimmed = raw.trim().to_owned();
    if trimmed.is_empty() {
        Ok(TotpPromptOutcome::Skipped)
    } else {
        Ok(TotpPromptOutcome::Provided(trimmed))
    }
}

fn validate_flag_domains(raw: &[String]) -> Result<Vec<String>> {
    let mut domains = Vec::with_capacity(raw.len());
    for item in raw {
        let validated = validate_domain_pattern(item)?;
        if !domains.contains(&validated) {
            domains.push(validated);
        }
    }
    if domains.is_empty() {
        return Err(BrowserError::InvalidArgument(
            "--domain <domain> is required in non-interactive / --password-stdin mode".to_owned(),
        ));
    }
    Ok(domains)
}

fn cancel_wizard() {
    let _ = cliclack::outro_cancel("Cancelled. No credential was saved.");
}

fn handle_wizard_io<T>(res: io::Result<T>) -> Result<Option<T>> {
    match res {
        Ok(val) => Ok(Some(val)),
        Err(err) if err.kind() == io::ErrorKind::Interrupted => Ok(None),
        Err(err) => Err(BrowserError::Io(err)),
    }
}
