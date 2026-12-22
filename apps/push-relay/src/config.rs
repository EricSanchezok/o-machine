// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Non-secret deployment settings and paths to separate, process-readable files.
//! Report the affected provider without echoing input, paths or file contents.

use om_ext_push::{crypto::Secret, relay::Provider};
use serde::Deserialize;
use std::{
    fs,
    net::SocketAddr,
    path::{Path, PathBuf},
};
use zeroize::Zeroizing;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Deployment {
    pub listen: SocketAddr,
    pub database: PathBuf,
    pub storage_key_file: PathBuf,
    pub application: String,
    pub routes: Vec<Route>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Route {
    pub provider: Provider,
    pub credentials_file: PathBuf,
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigurationError {
    #[error("Cannot load the relay configuration")]
    Invalid,
    #[error("The relay storage key must be a private 32-byte base64url file")]
    StorageKey,
    #[error("Invalid or duplicate provider configuration for {0:?}")]
    Provider(Provider),
}

impl Deployment {
    pub fn read(path: &Path) -> Result<Self, ConfigurationError> {
        let raw = fs::read_to_string(path).map_err(|_| ConfigurationError::Invalid)?;
        let mut config: Self = toml::from_str(&raw).map_err(|_| ConfigurationError::Invalid)?;
        let root = path.parent().ok_or(ConfigurationError::Invalid)?;
        config.database = root.join(config.database);
        config.storage_key_file = root.join(config.storage_key_file);
        for route in &mut config.routes {
            route.credentials_file = root.join(&route.credentials_file);
        }
        if config.routes.is_empty() || !valid_application(&config.application) {
            return Err(ConfigurationError::Invalid);
        }
        Ok(config)
    }

    pub fn storage_key(&self) -> Result<Secret, ConfigurationError> {
        let key = read_private(&self.storage_key_file).ok_or(ConfigurationError::StorageKey)?;
        Secret::parse(key.trim()).map_err(|_| ConfigurationError::StorageKey)
    }
}

pub(crate) fn valid_application(value: &str) -> bool {
    value.len() <= 180
        && value.contains('.')
        && value.split('.').all(|item| {
            item.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
                && item
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
        })
}

pub(crate) fn read_private(path: &Path) -> Option<Zeroizing<String>> {
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > 131_072 {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        if meta.permissions().mode() & 0o077 != 0 {
            return None;
        }
    }
    Some(Zeroizing::new(fs::read_to_string(path).ok()?))
}
