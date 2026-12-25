// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! One bounded, private directory per pairing. Neither an alias nor a document
//! address can confer access to another pairing's choices.

use super::{HomieStore, MachineProfile};
use crate::{HomieError, Result};
use host::fs::{ensure_secure_dir, write_secret_0600_atomic};
use om_ext_ui::client::MAX_CHOICES_BYTES;
use sha2::{Digest, Sha256};
use std::{fs, io::ErrorKind, path::PathBuf, sync::Mutex};

const MAX_SAVED_ANSWERS: usize = 128;
// Unpairing and committing a late calculation must never recreate an orphan.
static WRITER: Mutex<()> = Mutex::new(());

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct AnswerScope {
    name: String,
    digest: String,
}

impl AnswerScope {
    pub(crate) fn for_pairing(name: &str, profile: &MachineProfile) -> Self {
        let mut hash = Sha256::new();
        for field in [
            name,
            profile
                .machine_id
                .as_ref()
                .map_or("", proto::MachineId::as_str),
            profile.source_id.as_str(),
            &profile.token_id,
        ] {
            hash.update((field.len() as u64).to_be_bytes());
            hash.update(field.as_bytes());
        }
        hash.update(profile.paired_at_ms.to_be_bytes());
        Self {
            name: name.to_owned(),
            digest: proto::BlobId::from_sha256(hash.finalize().into())
                .as_str()
                .trim_start_matches("sha256:")
                .to_owned(),
        }
    }
}

impl HomieStore {
    fn choices_dir(&self, scope: &AnswerScope) -> PathBuf {
        self.layout
            .root_dir()
            .join("answer-choices")
            .join(&scope.digest)
    }

    pub(crate) fn answer_choices(&self, scope: &AnswerScope, key: &str) -> Result<Option<Vec<u8>>> {
        let file = self.choices_dir(scope).join(file_name(key)?);
        match fs::symlink_metadata(&file) {
            Ok(meta) if meta.is_file() && meta.len() <= MAX_CHOICES_BYTES as u64 => {
                Ok(Some(fs::read(file)?))
            }
            Ok(_) => Err(HomieError::Store("invalid answer choices".to_owned())),
            Err(err) if err.kind() == ErrorKind::NotFound => Ok(None),
            Err(err) => Err(err.into()),
        }
    }

    pub(crate) fn save_answer_choices(
        &self,
        scope: &AnswerScope,
        key: &str,
        bytes: &[u8],
    ) -> Result<()> {
        let _writer = WRITER
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let registry = self.load_machines()?;
        if registry.active.as_deref() != Some(scope.name.as_str())
            || registry
                .machines
                .get(&scope.name)
                .is_none_or(|p| &AnswerScope::for_pairing(&scope.name, p) != scope)
        {
            return Err(HomieError::NotConnected);
        }
        let dir = self.choices_dir(scope);
        let file = dir.join(file_name(key)?);
        ensure_secure_dir(&dir).map_err(|err| HomieError::Store(err.to_string()))?;
        write_secret_0600_atomic(&file, bytes).map_err(|err| HomieError::Store(err.to_string()))?;
        let mut previous = Vec::new();
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            if entry.path() != file && entry.file_type()?.is_file() {
                previous.push((entry.metadata()?.modified()?, entry.path()));
            }
        }
        previous.sort_unstable();
        for (_, path) in previous.iter().rev().skip(MAX_SAVED_ANSWERS - 1) {
            fs::remove_file(path)?;
        }
        Ok(())
    }

    pub(super) fn remove_answer_choices(&self, scope: &AnswerScope) -> Result<()> {
        let _writer = WRITER
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match fs::remove_dir_all(self.choices_dir(scope)) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == ErrorKind::NotFound => Ok(()),
            Err(err) => Err(err.into()),
        }
    }
}

fn file_name(key: &str) -> Result<&str> {
    if !proto::id::is_valid_sha256_digest(key) {
        return Err(HomieError::InvalidArgument(
            "invalid answer identity".to_owned(),
        ));
    }
    Ok(key.trim_start_matches("sha256:"))
}
