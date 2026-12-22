// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A direct upload has no channel delivery identity. Deferred readers keep source
//! materialization inside the same budget as a staged SQLite read.

use super::{RuntimeResult, upload_budget::UploadPermit};
use crate::{
    RoamieError,
    storage::{StorageError, validate_media},
};
use proto::{Bytes, event::BlobData};
use std::{io::Read, sync::Arc};

/// A single explicit upload, backed by host bytes or a deferred finite reader.
/// Keep the original source for retries. This value owns no outbox entry.
pub struct MediaUpload {
    mime: String,
    name: Option<String>,
    size_bytes: usize,
    source: Source,
}

enum Source {
    Buffer(Vec<u8>),
    Reader(Box<dyn Read + Send>),
}

struct UploadBody {
    content: Vec<u8>,
    // HTTP can keep a slice alive after cancellation or a response.
    _permit: Arc<UploadPermit>,
}

impl AsRef<[u8]> for UploadBody {
    fn as_ref(&self) -> &[u8] {
        &self.content
    }
}

impl MediaUpload {
    /// Transfer an existing host buffer without copying its contents.
    pub fn new(mime: String, name: Option<String>, content: Vec<u8>) -> Self {
        Self {
            mime,
            name,
            size_bytes: content.len(),
            source: Source::Buffer(content),
        }
    }

    /// Read a finite file on the blocking pool only after admission. The remaining
    /// length must match exactly. Use a fresh reader for each explicit retry.
    pub fn from_reader(
        mime: String,
        name: Option<String>,
        size_bytes: usize,
        reader: impl Read + Send + 'static,
    ) -> Self {
        Self {
            mime,
            name,
            size_bytes,
            source: Source::Reader(Box::new(reader)),
        }
    }

    pub(super) fn validated_size(&self) -> RuntimeResult<usize> {
        validate_media(&self.mime, self.size_bytes)?;
        Ok(self.size_bytes)
    }

    pub(super) fn into_blob(self, permit: Arc<UploadPermit>) -> RuntimeResult<BlobData> {
        let content = match self.source {
            Source::Buffer(content) => content,
            Source::Reader(reader) => read_declared_body(reader, self.size_bytes)?,
        };
        let bytes = Bytes::from_owner(UploadBody {
            content,
            _permit: permit,
        });
        Ok(BlobData::new(self.mime, self.name, bytes))
    }
}

fn read_declared_body(mut reader: impl Read, size_bytes: usize) -> RuntimeResult<Vec<u8>> {
    let mut buffer = Vec::new();
    buffer
        .try_reserve_exact(size_bytes)
        .map_err(|_| StorageError::Unavailable)?;
    buffer.resize(size_bytes, 0);
    if let Err(error) = reader.read_exact(&mut buffer) {
        if error.kind() == std::io::ErrorKind::UnexpectedEof {
            return Err(RoamieError::InvalidAttachment.into());
        }
        return Err(StorageError::from(error).into());
    }
    // Check for growth without allocating beyond the reservation. read_exact
    // also retries interrupted system calls when probing the final byte.
    match reader.read_exact(&mut [0]) {
        Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => Ok(buffer),
        Err(error) => Err(StorageError::from(error).into()),
        Ok(()) => Err(RoamieError::InvalidAttachment.into()),
    }
}
