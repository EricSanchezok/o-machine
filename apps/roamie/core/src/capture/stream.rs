// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! One recorder per call. Only completed speech crosses to the network worker.

use std::{
    collections::VecDeque,
    sync::{Mutex, MutexGuard},
};

use super::{
    CaptureBuffer, CaptureMode, CaptureObservation, FRAME_BYTES, FRAME_MS, HANDS_FREE_LIMIT_MS,
    Speaker, SpeechSignal, Utterance, wave,
};
use crate::{Result, RoamieError};

const MAX_PENDING_UTTERANCES: usize = 4;
const MAX_PENDING_BYTES: usize = HANDS_FREE_LIMIT_MS as usize / FRAME_MS as usize * FRAME_BYTES;

pub struct MicrophoneInput {
    state: Mutex<Option<Input>>,
}

struct Input {
    current: CaptureBuffer,
    ready: VecDeque<Utterance>,
    // A failed group may have a continuation whose start/end has not yet
    // reached the native event queue. Never submit that suffix by itself.
    rejected: usize,
}

impl MicrophoneInput {
    pub fn new(mode: CaptureMode) -> Self {
        Self {
            state: Mutex::new(Some(Input {
                current: CaptureBuffer::new(mode),
                ready: VecDeque::new(),
                rejected: 0,
            })),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Option<Input>> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub fn accept_frame(&self, pcm: &[u8], echo_controlled: bool) -> Result<CaptureObservation> {
        let mut guard = self.lock();
        let state = guard.as_mut().ok_or(RoamieError::StaleOperation)?;
        let mut observation = state.current.accept_frame(pcm, echo_controlled)?;
        if observation.signal == SpeechSignal::End {
            let closed = std::mem::replace(
                &mut state.current,
                CaptureBuffer::new(CaptureMode::HandsFree),
            );
            let utterance = Utterance(closed.recording);
            let queued = state.ready.iter().map(Utterance::len).sum::<usize>();
            if state.ready.len() >= MAX_PENDING_UTTERANCES
                || queued + utterance.len() > MAX_PENDING_BYTES
            {
                observation.signal = SpeechSignal::LimitReached;
                guard.take();
            } else {
                state.ready.push_back(utterance);
            }
        } else if observation.signal == SpeechSignal::LimitReached
            && state.current.mode != CaptureMode::Hold
        {
            guard.take();
        }
        Ok(observation)
    }

    /// A start on the input thread can precede its notification on the host queue.
    /// In that gap a reply must not claim the speaker.
    pub fn prepare_playback(&self) -> bool {
        let mut guard = self.lock();
        let Some(state) = guard.as_mut() else {
            return false;
        };
        if state.current.mode != CaptureMode::HandsFree
            || state.current.speaker != Speaker::Idle
            || state.current.started
            || !state.ready.is_empty()
        {
            return false;
        }
        state.current.speaker = Speaker::Preparing;
        true
    }

    /// Waiting for synthesis cannot produce speaker echo. Start the extra
    /// confirmation window only when the device takes its first audio.
    pub fn playback_started(&self) {
        if let Some(state) = self.lock().as_mut()
            && state.current.speaker == Speaker::Preparing
        {
            state.current.speaker = Speaker::Playing;
        }
    }

    /// Keep detection history and any syllable already in progress.
    pub fn playback_finished(&self) {
        if let Some(state) = self.lock().as_mut() {
            state.current.speaker = Speaker::Idle;
        }
    }

    /// Take one completed utterance on the recognition worker. The join search
    /// and WAV framing run outside the recorder lock, never on the audio thread.
    pub fn take_utterance(&self) -> Result<Vec<zeroize::Zeroizing<Vec<u8>>>> {
        let utterance = {
            let mut guard = self.lock();
            let input = guard.as_mut().ok_or(RoamieError::StaleOperation)?;
            let next = input.ready.pop_front().ok_or(RoamieError::StaleOperation)?;
            if input.rejected != 0 {
                input.rejected -= 1;
                return Err(RoamieError::InvalidAttachment);
            }
            next
        };
        utterance.into_waves()
    }

    pub(crate) fn reject_group(&self, acknowledged: usize) -> Result<()> {
        let mut guard = self.lock();
        let input = guard.as_mut().ok_or(RoamieError::StaleOperation)?;
        if acknowledged > input.ready.len() {
            return Err(RoamieError::StaleOperation);
        }
        input.ready.drain(..acknowledged);
        input.rejected = input.ready.len() + usize::from(input.current.started);
        Ok(())
    }

    pub(crate) fn require_open(&self) -> Result<()> {
        self.lock()
            .as_ref()
            .map(|_| ())
            .ok_or(RoamieError::StaleOperation)
    }

    pub(crate) fn has_speech(&self) -> Result<bool> {
        let guard = self.lock();
        let state = guard.as_ref().ok_or(RoamieError::StaleOperation)?;
        Ok(state.current.started || !state.ready.is_empty())
    }

    /// A deliberate recording is consumed once, even when invalid.
    pub fn finish_wave(&self) -> Result<Vec<u8>> {
        let state = self.lock().take().ok_or(RoamieError::StaleOperation)?;
        if state.current.mode != CaptureMode::Hold {
            return Err(RoamieError::InvalidTransition);
        }
        let mut recording = state.current.recording;
        wave::finalize_capture(&mut recording).map_err(|_| RoamieError::InvalidAttachment)?;
        Ok(std::mem::take(&mut *recording))
    }

    pub fn discard(&self) {
        self.lock().take();
    }
}
