// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Canonical mono PCM16 WAV at the Control boundary. Never allocate from a RIFF length.

use base64::{Engine as _, engine::general_purpose::STANDARD};
use thiserror::Error;

pub const CAPTURE_RATE: u32 = 16_000;
pub const PLAYBACK_RATE: u32 = 24_000;
pub const HEADER_BYTES: usize = 44;
pub const MIN_CAPTURE_MS: u32 = 100;
pub const MAX_CAPTURE_MS: u32 = 30_000;
const BYTES_PER_MS: usize = CAPTURE_RATE as usize * 2 / 1000;
pub const MAX_CAPTURE_BYTES: usize = HEADER_BYTES + MAX_CAPTURE_MS as usize * BYTES_PER_MS;
pub const MAX_PLAYBACK_BYTES: usize = HEADER_BYTES + 25 * 24_000 * 2;

#[derive(Error, Debug, PartialEq, Eq)]
#[error("expected a bounded mono PCM16 WAVE file")]
pub struct InvalidWave;

/// Complete a client recording in place. The caller reserves `HEADER_BYTES`
/// before its samples. This avoids a second full-size copy of microphone input.
pub fn finalize_capture(bytes: &mut [u8]) -> Result<(), InvalidWave> {
    if !(HEADER_BYTES..=MAX_CAPTURE_BYTES).contains(&bytes.len()) {
        return Err(InvalidWave);
    }
    let encoded = header(CAPTURE_RATE, bytes.len() - HEADER_BYTES)?;
    bytes[..HEADER_BYTES].copy_from_slice(&encoded);
    check_capture(bytes)
}

/// Eligibility for an explicitly recorded clip. Automatic speech detection is a client policy.
pub fn has_audible_samples(pcm: &[u8]) -> bool {
    pcm.as_chunks::<2>()
        .0
        .iter()
        .any(|pair| i16::from_le_bytes(*pair).unsigned_abs() >= 16)
}

pub fn check_capture(bytes: &[u8]) -> Result<(), InvalidWave> {
    check_header(bytes, CAPTURE_RATE, MAX_CAPTURE_BYTES)?;
    // Do not send accidental taps, silent buffers, or captures shorter than 100 ms.
    if bytes.len() < HEADER_BYTES + MIN_CAPTURE_MS as usize * BYTES_PER_MS
        || !has_audible_samples(&bytes[HEADER_BYTES..])
    {
        return Err(InvalidWave);
    }
    Ok(())
}

pub fn check_playback(bytes: &[u8]) -> Result<(), InvalidWave> {
    check_header(bytes, PLAYBACK_RATE, MAX_PLAYBACK_BYTES)
}

fn check_header(bytes: &[u8], rate: u32, limit: usize) -> Result<(), InvalidWave> {
    if bytes.len() <= HEADER_BYTES
        || bytes.len() > limit
        || !bytes.len().is_multiple_of(2)
        || bytes[..HEADER_BYTES] != header(rate, bytes.len() - HEADER_BYTES)?
    {
        return Err(InvalidWave);
    }
    Ok(())
}

pub(crate) fn decode(encoded: &str, limit: usize) -> Result<Vec<u8>, InvalidWave> {
    if encoded.len() > limit.div_ceil(3) * 4 {
        return Err(InvalidWave);
    }
    STANDARD.decode(encoded).map_err(|_| InvalidWave)
}

fn header(rate: u32, size: usize) -> Result<[u8; HEADER_BYTES], InvalidWave> {
    let length = u32::try_from(size).map_err(|_| InvalidWave)?;
    let mut bytes = *b"RIFF....WAVEfmt \x10\0\0\0\x01\0\x01\0........\x02\0\x10\0data....";
    bytes[4..8].copy_from_slice(&(length + 36).to_le_bytes());
    bytes[24..28].copy_from_slice(&rate.to_le_bytes());
    bytes[28..32].copy_from_slice(&(rate * 2).to_le_bytes());
    bytes[40..44].copy_from_slice(&length.to_le_bytes());
    Ok(bytes)
}

/// `DashScope` uses streaming size sentinels for both RIFF and data on some completed downloads.
/// Only accept those sentinels at the trusted provider boundary. Normalize to exact lengths
/// before returning bytes to a client. A truncated, normally sized file remains invalid.
#[cfg(feature = "host")]
pub fn normalize_download(bytes: &[u8]) -> Result<Vec<u8>, InvalidWave> {
    if bytes.len() <= HEADER_BYTES
        || bytes.len() > MAX_PLAYBACK_BYTES
        || !bytes.starts_with(b"RIFF")
        || &bytes[8..12] != b"WAVE"
    {
        return Err(InvalidWave);
    }
    let declared = length_at(bytes, 4)?;
    if declared < 0x7fff_0000 && declared != bytes.len() - 8 {
        return Err(InvalidWave);
    }
    let mut cursor = 12;
    let mut pcm_format = false;
    let mut samples = None;
    while cursor < bytes.len() {
        let chunk = bytes.get(cursor..cursor + 8).ok_or(InvalidWave)?;
        let length = length_at(chunk, 4)?;
        cursor += 8;
        let is_audio = &chunk[..4] == b"data";
        let size = if is_audio && length >= 0x7fff_0000 && declared >= 0x7fff_0000 {
            bytes.len() - cursor
        } else {
            length
        };
        if size > bytes.len() - cursor {
            return Err(InvalidWave);
        }
        let content = &bytes[cursor..cursor + size];
        match &chunk[..4] {
            b"fmt " if !pcm_format && content == &header(PLAYBACK_RATE, 0)?[20..36] => {
                pcm_format = true;
            }
            b"data" if pcm_format && samples.is_none() => samples = Some(content),
            b"fmt " | b"data" => return Err(InvalidWave),
            _ => {}
        }
        cursor += size + size % 2;
    }
    let samples = samples.ok_or(InvalidWave)?;
    if cursor != bytes.len() || samples.is_empty() || !samples.len().is_multiple_of(2) {
        return Err(InvalidWave);
    }
    playback_wave(samples)
}

/// Apply the canonical header to actual samples, never to a provider-supplied length.
#[cfg(feature = "host")]
pub(crate) fn playback_wave(samples: &[u8]) -> Result<Vec<u8>, InvalidWave> {
    if samples.is_empty()
        || !samples.len().is_multiple_of(2)
        || samples.len() > MAX_PLAYBACK_BYTES - HEADER_BYTES
    {
        return Err(InvalidWave);
    }
    let mut wave = Vec::with_capacity(HEADER_BYTES + samples.len());
    wave.extend_from_slice(&header(PLAYBACK_RATE, samples.len())?);
    wave.extend_from_slice(samples);
    Ok(wave)
}

/// Canonical 24 kHz mono PCM16 header length for incremental streaming.
#[cfg(feature = "host")]
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum StreamWaveLength {
    Exact(usize),
    Unbounded,
}

/// Only the exact PCM layout can be played incrementally. Files with metadata
/// or another header layout go through whole-file validation instead.
#[cfg(feature = "host")]
pub(crate) fn stream_length(bytes: &[u8]) -> Result<StreamWaveLength, InvalidWave> {
    let prefix = bytes.get(..HEADER_BYTES).ok_or(InvalidWave)?;
    let declared = length_at(prefix, 4)?;
    let samples = length_at(prefix, 40)?;
    let expected = header(PLAYBACK_RATE, 0)?;
    if prefix[..4] != expected[..4] || prefix[8..40] != expected[8..40] {
        return Err(InvalidWave);
    }
    if samples >= 0x7fff_0000 && declared >= 0x7fff_0000 {
        return Ok(StreamWaveLength::Unbounded);
    }
    if samples == 0
        || !samples.is_multiple_of(2)
        || samples > MAX_PLAYBACK_BYTES - HEADER_BYTES
        || declared != samples + 36
    {
        return Err(InvalidWave);
    }
    Ok(StreamWaveLength::Exact(samples + HEADER_BYTES))
}

#[cfg(feature = "host")]
fn length_at(bytes: &[u8], offset: usize) -> Result<usize, InvalidWave> {
    let word = bytes.get(offset..offset + 4).ok_or(InvalidWave)?;
    Ok(u32::from_le_bytes(word.try_into().map_err(|_| InvalidWave)?) as usize)
}
