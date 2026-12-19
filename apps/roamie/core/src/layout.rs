// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Host-selected roots. The host resolves sandbox paths and symlinks before construction.

use std::path::{Component, Path, PathBuf};

use crate::{Result, RoamieError};

#[derive(Clone, PartialEq, Eq)]
pub struct RoamieLayout {
    data: PathBuf,
    cache: PathBuf,
    logs: PathBuf,
}

impl RoamieLayout {
    /// Cache or log cleanup must never recursively remove durable pending content.
    pub fn new(
        data_directory: PathBuf,
        cache_directory: PathBuf,
        log_directory: PathBuf,
    ) -> Result<Self> {
        let roots = [&data_directory, &cache_directory, &log_directory];
        for (index, root) in roots.iter().enumerate() {
            if !root.is_absolute()
                || root.components().any(|part| part == Component::ParentDir)
                || roots[..index]
                    .iter()
                    .any(|other| root.starts_with(other) || other.starts_with(root))
            {
                return Err(RoamieError::InvalidDirectoryLayout);
            }
        }
        Ok(Self {
            data: data_directory,
            cache: cache_directory,
            logs: log_directory,
        })
    }

    pub fn data_directory(&self) -> &Path {
        &self.data
    }
    pub fn cache_directory(&self) -> &Path {
        &self.cache
    }
    pub fn log_directory(&self) -> &Path {
        &self.logs
    }
}
