// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Secure local CLI profile storage and the narrowly scoped Contact client transport.

use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use proto::{ContactClientRequest, MachineId, Value};
use sdk::OMachineClient;
use sdk::cli::ExtensionCliTarget;
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::contract::{ContactError, ProfileInitResponse, Result};
use crate::env::config_dir;

const PROFILE_FILE_LIMIT_BYTES: u64 = 16 * 1024;
const PROFILE_DIRECTORY: &str = "contact";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContactClientProfile {
    pub profile_id: String,
    pub machine_id: MachineId,
    pub endpoint: String,
    pub credential: String,
}

impl std::fmt::Debug for ContactClientProfile {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ContactClientProfile")
            .field("profile_id", &self.profile_id)
            .field("machine_id", &self.machine_id)
            .field("endpoint", &self.endpoint)
            .field("credential", &"[REDACTED]")
            .finish()
    }
}

/// Creates or selects a named CLI profile and stores its one-time Contact credential privately.
pub async fn initialize_profile(
    target: &ExtensionCliTarget,
    profile_id: &str,
    allowed_contacts: Vec<MachineId>,
    allowed_operations: Vec<String>,
) -> Result<PathBuf> {
    let path = profile_path(profile_id)?;
    if path.exists() {
        let profile = read_profile(&path)?;
        verify_target_machine(target, &profile.machine_id).await?;
        return Ok(path);
    }
    let client = build_control_client(target)?;
    let machine_id = client
        .identity()
        .fetch(false)
        .await
        .map_err(|error| ContactError::Identity(format!("verify target O-Machine: {error}")))?
        .machine_id;
    let mut payload = serde_json::json!({
        "name": profile_id,
        "allowed_contacts": allowed_contacts,
    });
    if !allowed_operations.is_empty() {
        payload["allowed_operations"] =
            serde_json::to_value(&allowed_operations).map_err(|error| {
                ContactError::Internal(format!("encode allowed operations: {error}"))
            })?;
    }
    let response = client
        .control_ok("contact.profile.init", payload)
        .await
        .map_err(|error| ContactError::Transport(format!("initialize Contact profile: {error}")))?;
    let initialized: ProfileInitResponse = serde_json::from_value(response).map_err(|error| {
        ContactError::Internal(format!("decode profile initialization: {error}"))
    })?;
    let endpoint = first_target_endpoint(target)?;
    let profile = ContactClientProfile {
        profile_id: initialized.profile_id,
        machine_id,
        endpoint,
        credential: initialized.credential,
    };
    write_profile(&path, &profile)?;
    Ok(path)
}

/// Sends one operation to the Contact-only local Gateway route.
pub async fn contact_operation(
    target: &ExtensionCliTarget,
    profile_id: &str,
    operation: &str,
    payload: Value,
) -> Result<Value> {
    let path = profile_path(profile_id)?;
    let profile = read_profile(&path)?;
    verify_target_machine(target, &profile.machine_id).await?;
    let request = ContactClientRequest {
        operation: operation.to_owned(),
        payload,
    };
    let body = serde_json::to_vec(&request).map_err(|error| {
        ContactError::Internal(format!("encode Contact client request: {error}"))
    })?;
    let url = format!(
        "{}/v1/contact/client",
        profile.endpoint.trim_end_matches('/')
    );
    let response = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .connect_timeout(Duration::from_secs(5))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|error| {
            ContactError::Transport(format!("build Contact client transport: {error}"))
        })?
        .post(url)
        .bearer_auth(&profile.credential)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body)
        .send()
        .await
        .map_err(|error| ContactError::Transport(format!("Contact request failed: {error}")))?;
    let status = response.status();
    if !status.is_success() {
        return Err(ContactError::Transport(format!(
            "Contact Gateway returned HTTP {status}"
        )));
    }
    let response_bytes = response
        .bytes()
        .await
        .map_err(|error| ContactError::Transport(format!("read Contact response: {error}")))?;
    serde_json::from_slice(&response_bytes)
        .map_err(|error| ContactError::Transport(format!("decode Contact response: {error}")))
}

/// Calls an owner-only Contact management operation through the normal local Control Plane.
pub async fn operator_operation(
    target: &ExtensionCliTarget,
    action: &str,
    payload: Value,
) -> Result<Value> {
    let client = build_control_client(target)?;
    let namespace = target.resolve_control_namespace(None, "contact");
    client
        .control_ok(&format!("{namespace}.{action}"), payload)
        .await
        .map_err(|error| ContactError::Transport(format!("contact.{action} failed: {error}")))
}

/// Removes a revoked profile credential from the local CLI configuration.
pub fn remove_profile(profile_id: &str) -> Result<bool> {
    let path = profile_path(profile_id)?;
    match fs::remove_file(&path) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(ContactError::Storage(format!(
            "remove profile file '{}': {error}",
            path.display()
        ))),
    }
}

fn build_control_client(target: &ExtensionCliTarget) -> Result<OMachineClient> {
    target
        .build_client()
        .map_err(|error| ContactError::Transport(error.clone()))
}

async fn verify_target_machine(target: &ExtensionCliTarget, expected: &MachineId) -> Result<()> {
    let client = build_control_client(target)?;
    let identity = client.identity().fetch(false).await.map_err(|error| {
        ContactError::Identity(format!("verify Contact profile target: {error}"))
    })?;
    if &identity.machine_id != expected {
        return Err(ContactError::Identity(format!(
            "Contact profile is bound to '{}', current target is '{}'",
            expected, identity.machine_id
        )));
    }
    Ok(())
}

fn first_target_endpoint(target: &ExtensionCliTarget) -> Result<String> {
    let endpoint = target
        .endpoints
        .iter()
        .flat_map(|raw| raw.split(','))
        .map(str::trim)
        .find(|value| !value.is_empty())
        .ok_or_else(|| ContactError::InvalidArgument("missing O-Machine endpoint".to_owned()))?;
    let parsed = url::Url::parse(endpoint)
        .map_err(|_| ContactError::InvalidArgument("invalid O-Machine endpoint URL".to_owned()))?;
    if parsed.scheme() != "https" && !is_loopback(&parsed) {
        return Err(ContactError::InvalidArgument(
            "Contact profile credentials require HTTPS except on loopback".to_owned(),
        ));
    }
    Ok(endpoint.trim_end_matches('/').to_owned())
}

fn is_loopback(url: &url::Url) -> bool {
    url.host_str().is_some_and(|host| {
        host.eq_ignore_ascii_case("localhost")
            || host
                .parse::<std::net::IpAddr>()
                .is_ok_and(|address| address.is_loopback())
    })
}

fn profile_path(profile_id: &str) -> Result<PathBuf> {
    if !proto::contact::valid_profile_id(profile_id) {
        return Err(ContactError::InvalidArgument(
            "invalid Contact profile name".to_owned(),
        ));
    }
    Ok(config_dir()
        .join(PROFILE_DIRECTORY)
        .join(format!("{profile_id}.json")))
}

fn read_profile(path: &Path) -> Result<ContactClientProfile> {
    let metadata = fs::metadata(path)
        .map_err(|error| ContactError::NotFound(format!("read local Contact profile: {error}")))?;
    if metadata.len() > PROFILE_FILE_LIMIT_BYTES {
        return Err(ContactError::Storage(
            "Contact profile file exceeds its size limit".to_owned(),
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        if metadata.permissions().mode() & 0o077 != 0 {
            return Err(ContactError::Storage(
                "Contact profile file must be private (0600)".to_owned(),
            ));
        }
    }
    let contents = fs::read_to_string(path)
        .map_err(|error| ContactError::Storage(format!("read Contact profile file: {error}")))?;
    serde_json::from_str(&contents)
        .map_err(|error| ContactError::Storage(format!("decode Contact profile file: {error}")))
}

fn write_profile(path: &Path, profile: &ContactClientProfile) -> Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| ContactError::Storage("Contact profile path has no parent".to_owned()))?;
    fs::create_dir_all(parent).map_err(|error| {
        ContactError::Storage(format!("create Contact profile directory: {error}"))
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(parent, fs::Permissions::from_mode(0o700)).map_err(|error| {
            ContactError::Storage(format!("secure Contact profile directory: {error}"))
        })?;
    }
    let contents = serde_json::to_vec(profile)
        .map_err(|error| ContactError::Storage(format!("encode Contact profile file: {error}")))?;
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let mut file = options.open(path).map_err(|error| {
        ContactError::Storage(format!(
            "create Contact profile file '{}': {error}",
            path.display()
        ))
    })?;
    file.write_all(&contents)
        .map_err(|error| ContactError::Storage(format!("write Contact profile file: {error}")))?;
    file.sync_all()
        .map_err(|error| ContactError::Storage(format!("sync Contact profile file: {error}")))?;
    Ok(())
}

/// Zeroizing local copy of a profile token for integrations that need explicit lifetime control.
pub fn redacted_credential(profile: &ContactClientProfile) -> Zeroizing<String> {
    Zeroizing::new(profile.credential.clone())
}
