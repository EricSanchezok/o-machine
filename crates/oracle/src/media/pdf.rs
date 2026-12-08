// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure-Rust PDF pre-flight validation (`%PDF-` signature, encryption rejection, and exact page
//! count check across compressed PDF 1.5+ object streams via `lopdf`).

use lopdf::{Document, Error as PdfError};
use proto::Bytes;
use proto::oracle::MediaPolicy;

use crate::media::cache::CompiledAsset;

/// Validates `raw` PDF bytes against `policy` (`max_pdf_bytes`, `%PDF-` header, unencrypted, and
/// `1..=max_pdf_pages`) before transmitting bytes upstream.
pub(crate) fn validate_pdf(raw: Bytes, policy: &MediaPolicy) -> CompiledAsset {
    if raw.len() > policy.max_pdf_bytes {
        return CompiledAsset::Rejected(format!(
            "size {} bytes exceeds max_pdf_bytes ({} bytes)",
            raw.len(),
            policy.max_pdf_bytes
        ));
    }

    let header_window = &raw[..raw.len().min(1024)];
    if !header_window.windows(5).any(|w| w == b"%PDF-") {
        return CompiledAsset::Rejected(
            "invalid PDF payload (missing %PDF- signature); use a specialist tool to inspect"
                .to_owned(),
        );
    }

    let doc = match Document::load_mem(&raw) {
        Ok(doc) => doc,
        Err(PdfError::InvalidPassword | PdfError::Decryption(_) | PdfError::AlreadyEncrypted) => {
            return CompiledAsset::Rejected(
                "PDF is password-protected or encrypted and cannot be sent inline".to_owned(),
            );
        }
        Err(err) => {
            return CompiledAsset::Rejected(format!(
                "PDF failed pre-flight validation ({err}); use a specialist tool to inspect"
            ));
        }
    };

    if doc.is_encrypted() || doc.was_encrypted() || doc.trailer.has(b"Encrypt") {
        return CompiledAsset::Rejected("PDF is encrypted and cannot be sent inline".to_owned());
    }

    let page_count = doc.get_pages().len();
    if page_count == 0 {
        return CompiledAsset::Rejected(
            "PDF contains 0 valid pages and cannot be sent inline".to_owned(),
        );
    }
    if page_count > policy.max_pdf_pages {
        return CompiledAsset::Rejected(format!(
            "PDF has {page_count} pages, exceeding max_pdf_pages ({})",
            policy.max_pdf_pages
        ));
    }

    CompiledAsset::Ready {
        mime: "application/pdf".to_owned(),
        bytes: raw,
    }
}
