// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

package dev.omachine.roamie.bridge

import uniffi.o_machine_roamie_ffi.CaptureObservation
import uniffi.o_machine_roamie_ffi.SpeechCapture
import uniffi.o_machine_roamie_ffi.SpeechSignal

/** Called exclusively on the real-time microphone thread. Speaker pause/stop runs
 * immediately; state and meter updates are handed off without touching JSI. */
internal class InputFrames(
    private val capture: GuardedCapture<SpeechCapture>,
    private val playback: CallPlayback?,
    private val onSignal: (CaptureObservation) -> Unit,
    private val onObservation: (CaptureObservation) -> Unit,
) {
    private var frames = 0

    fun accept(pcm: ByteArray, echoControlled: Boolean): Boolean {
        val observation = capture.useIfOpen { it.acceptFrame(pcm, echoControlled) } ?: return false
        frames += 1
        val signal = observation.signal
        if (signal == SpeechSignal.START) playback?.interrupt()
        val pauseChanged = playback?.setPaused(observation.pausePlayback) == true
        if (signal != SpeechSignal.NONE) {
            onSignal(observation)
        } else if (frames == 1 || frames % 3 == 0 || pauseChanged) {
            onObservation(observation)
        }
        return signal != SpeechSignal.LIMIT_REACHED
    }
}
