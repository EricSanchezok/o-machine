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
// Upper bound on queued entries including zero-byte tombstones for discarded continuations.
const MAX_QUEUED_SLOTS: usize = 32;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ClosedReason {
    Discarded,
    LimitReached,
}

enum StreamState {
    Open(Box<Input>),
    Closed(ClosedReason),
}

enum QueuedUtterance {
    Audio { id: u64, audio: Utterance },
    Discarded,
}

pub(crate) enum NextUtterance {
    Ready(Vec<zeroize::Zeroizing<Vec<u8>>>),
    AlreadyDiscarded,
}

pub struct MicrophoneInput {
    state: Mutex<StreamState>,
}

struct Input {
    current: CaptureBuffer,
    ready: VecDeque<QueuedUtterance>,
    next_utterance_id: u64,
    active_utterance_id: Option<u64>,
    // Every utterance whose ID is <= discarded_through belongs to a failed group
    // and must be dropped silently without rejecting newer utterances.
    discarded_through: u64,
}

fn open_ref(state: &StreamState) -> Result<&Input> {
    match state {
        StreamState::Open(input) => Ok(input),
        StreamState::Closed(ClosedReason::LimitReached) => Err(RoamieError::AudioTooLong),
        StreamState::Closed(ClosedReason::Discarded) => Err(RoamieError::StaleOperation),
    }
}

fn open_mut(state: &mut StreamState) -> Result<&mut Input> {
    match state {
        StreamState::Open(input) => Ok(input),
        StreamState::Closed(ClosedReason::LimitReached) => Err(RoamieError::AudioTooLong),
        StreamState::Closed(ClosedReason::Discarded) => Err(RoamieError::StaleOperation),
    }
}

impl MicrophoneInput {
    pub fn new(mode: CaptureMode) -> Self {
        Self {
            state: Mutex::new(StreamState::Open(Box::new(Input {
                current: CaptureBuffer::new(mode),
                ready: VecDeque::new(),
                next_utterance_id: 1,
                active_utterance_id: None,
                discarded_through: 0,
            }))),
        }
    }

    fn lock(&self) -> MutexGuard<'_, StreamState> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub fn closed_reason(&self) -> Option<ClosedReason> {
        match &*self.lock() {
            StreamState::Open(_) => None,
            StreamState::Closed(reason) => Some(*reason),
        }
    }

    pub fn accept_frame(&self, pcm: &[u8], echo_controlled: bool) -> Result<CaptureObservation> {
        // Release replaced buffers or closed detector state after dropping the mutex.
        let mut dropped_state = None;
        let mut dropped_utterance = None;
        let result = {
            let mut guard = self.lock();
            let state = open_mut(&mut guard)?;
            let mut observation = state.current.accept_frame(pcm, echo_controlled)?;
            if state.current.mode == CaptureMode::HandsFree {
                if observation.signal == SpeechSignal::Start {
                    let id = state.next_utterance_id;
                    state.next_utterance_id =
                        id.checked_add(1).ok_or(RoamieError::CounterExhausted)?;
                    state.active_utterance_id = Some(id);
                } else if observation.signal == SpeechSignal::End {
                    let id = state.active_utterance_id.take().unwrap_or_else(|| {
                        let id = state.next_utterance_id;
                        state.next_utterance_id = id.saturating_add(1);
                        id
                    });
                    let utterance = state.current.take_utterance_and_reset();
                    if id <= state.discarded_through {
                        dropped_utterance = Some(utterance);
                        if state.ready.len() >= MAX_QUEUED_SLOTS {
                            observation.signal = SpeechSignal::LimitReached;
                            dropped_state = Some(std::mem::replace(
                                &mut *guard,
                                StreamState::Closed(ClosedReason::LimitReached),
                            ));
                        } else {
                            state.ready.push_back(QueuedUtterance::Discarded);
                        }
                    } else {
                        let active_count = state
                            .ready
                            .iter()
                            .filter(|item| matches!(item, QueuedUtterance::Audio { .. }))
                            .count();
                        let queued_bytes: usize = state
                            .ready
                            .iter()
                            .map(|item| match item {
                                QueuedUtterance::Audio { audio, .. } => audio.len(),
                                QueuedUtterance::Discarded => 0,
                            })
                            .sum();
                        if active_count >= MAX_PENDING_UTTERANCES
                            || queued_bytes + utterance.len() > MAX_PENDING_BYTES
                            || state.ready.len() >= MAX_QUEUED_SLOTS
                        {
                            dropped_utterance = Some(utterance);
                            observation.signal = SpeechSignal::LimitReached;
                            dropped_state = Some(std::mem::replace(
                                &mut *guard,
                                StreamState::Closed(ClosedReason::LimitReached),
                            ));
                        } else {
                            state.ready.push_back(QueuedUtterance::Audio {
                                id,
                                audio: utterance,
                            });
                        }
                    }
                } else if observation.signal == SpeechSignal::LimitReached {
                    dropped_state = Some(std::mem::replace(
                        &mut *guard,
                        StreamState::Closed(ClosedReason::LimitReached),
                    ));
                }
            }
            Ok(observation)
        };
        drop(dropped_utterance);
        drop(dropped_state);
        result
    }

    /// A start on the input thread can precede its notification on the host queue.
    /// In that gap a reply must not claim the speaker.
    pub fn prepare_playback(&self) -> bool {
        let mut guard = self.lock();
        let Ok(state) = open_mut(&mut guard) else {
            return false;
        };
        let has_ready_audio = state
            .ready
            .iter()
            .any(|item| matches!(item, QueuedUtterance::Audio { .. }));
        if state.current.mode != CaptureMode::HandsFree
            || state.current.speaker != Speaker::Idle
            || state.current.started
            || has_ready_audio
        {
            return false;
        }
        state.current.speaker = Speaker::Preparing;
        true
    }

    /// Waiting for synthesis cannot produce speaker echo. Start the extra
    /// confirmation window only when the device takes its first audio.
    pub fn playback_started(&self) {
        if let StreamState::Open(state) = &mut *self.lock()
            && state.current.speaker == Speaker::Preparing
        {
            state.current.speaker = Speaker::Playing;
        }
    }

    /// Keep detection history and any syllable already in progress.
    pub fn playback_finished(&self) {
        if let StreamState::Open(state) = &mut *self.lock() {
            state.current.speaker = Speaker::Idle;
        }
    }

    /// Take one completed utterance on the recognition worker. The join search
    /// and WAV framing run outside the recorder lock, never on the audio thread.
    pub fn take_utterance(&self) -> Result<Vec<zeroize::Zeroizing<Vec<u8>>>> {
        match self.take_next_utterance()? {
            NextUtterance::Ready(waves) => Ok(waves),
            NextUtterance::AlreadyDiscarded => Err(RoamieError::StaleOperation),
        }
    }

    pub(crate) fn take_next_utterance(&self) -> Result<NextUtterance> {
        let next = {
            let mut guard = self.lock();
            let input = open_mut(&mut guard)?;
            input.ready.pop_front().ok_or(RoamieError::StaleOperation)?
        };
        match next {
            QueuedUtterance::Discarded => Ok(NextUtterance::AlreadyDiscarded),
            QueuedUtterance::Audio { audio, .. } => Ok(NextUtterance::Ready(audio.into_waves()?)),
        }
    }

    /// Retire every utterance belonging to the failed group: drop `acknowledged`
    /// already-absorbed completions, mark any in-flight or in-progress utterance
    /// started before this failure as discarded, and release their audio bytes.
    pub(crate) fn discard_failed_group(&self, acknowledged: usize) -> Result<()> {
        let mut released = Vec::new();
        let result = {
            let mut guard = self.lock();
            let input = open_mut(&mut guard)?;
            if acknowledged > input.ready.len() {
                return Err(RoamieError::StaleOperation);
            }
            for item in input.ready.drain(..acknowledged) {
                if let QueuedUtterance::Audio { audio, .. } = item {
                    released.push(audio);
                }
            }
            let cutoff = input.next_utterance_id.saturating_sub(1);
            input.discarded_through = input.discarded_through.max(cutoff);
            for item in &mut input.ready {
                if let QueuedUtterance::Audio { id, .. } = *item
                    && id <= input.discarded_through
                {
                    let replaced = std::mem::replace(item, QueuedUtterance::Discarded);
                    if let QueuedUtterance::Audio { audio, .. } = replaced {
                        released.push(audio);
                    }
                }
            }
            Ok(())
        };
        drop(released);
        result
    }

    pub(crate) fn require_open(&self) -> Result<()> {
        let guard = self.lock();
        open_ref(&guard).map(|_| ())
    }

    pub(crate) fn has_speech(&self) -> Result<bool> {
        let guard = self.lock();
        let state = open_ref(&guard)?;
        let active_live = state
            .active_utterance_id
            .is_some_and(|id| id > state.discarded_through);
        let ready_live = state
            .ready
            .iter()
            .any(|item| matches!(item, QueuedUtterance::Audio { .. }));
        Ok(active_live || ready_live)
    }

    /// A deliberate recording is consumed once, even when invalid.
    pub fn finish_wave(&self) -> Result<Vec<u8>> {
        let previous = {
            let mut guard = self.lock();
            open_ref(&guard)?;
            std::mem::replace(&mut *guard, StreamState::Closed(ClosedReason::Discarded))
        };
        let StreamState::Open(mut state) = previous else {
            return Err(RoamieError::StaleOperation);
        };
        if state.current.mode != CaptureMode::Hold {
            return Err(RoamieError::InvalidTransition);
        }
        let mut recording = std::mem::take(&mut state.current.recording);
        drop(state);
        wave::finalize_capture(&mut recording).map_err(|_| RoamieError::InvalidAttachment)?;
        Ok(std::mem::take(&mut *recording))
    }

    pub fn discard(&self) {
        let previous = {
            let mut guard = self.lock();
            std::mem::replace(&mut *guard, StreamState::Closed(ClosedReason::Discarded))
        };
        drop(previous);
    }
}
