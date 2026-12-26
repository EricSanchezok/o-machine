// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

package dev.omachine.roamie.bridge

import dev.omachine.roamie.audio.SpeechOutput
import uniffi.o_machine_roamie_ffi.SpeechCapture

/**
 * The microphone can pause, resume or interrupt while AudioTrack is still being built.
 * Publish a player and apply the latest decision under the same lock. Construction,
 * network reads, draining and releasing hardware stay outside it.
 */
internal class CallPlayback(private val diagnostics: CallDiagnostics) {
    private enum class State { IDLE, READY, PAUSED, INTERRUPTED }

    private var state = State.IDLE
    private var output: SpeechOutput? = null
    private var capture: GuardedCapture<SpeechCapture>? = null

    val interrupted: Boolean
        @Synchronized get() = state == State.INTERRUPTED

    @Synchronized fun prepare(capture: GuardedCapture<SpeechCapture>): Boolean {
        if (state != State.IDLE || capture.useIfOpen { it.preparePlayback() } != true) return false
        this.capture = capture
        state = State.READY
        return true
    }

    @Synchronized fun attach(player: SpeechOutput): Boolean {
        if (state == State.IDLE || state == State.INTERRUPTED || output != null) return false
        player.setPaused(state == State.PAUSED)
        output = player
        return true
    }

    @Synchronized fun started(player: SpeechOutput) {
        if (output !== player || state == State.INTERRUPTED) return
        capture?.useIfOpen { it.playbackStarted() }
        diagnostics.record(CallDiagnostics.Event.PLAYING)
    }

    @Synchronized fun setPaused(paused: Boolean) {
        if (state == State.IDLE || state == State.INTERRUPTED) return
        state = if (paused) State.PAUSED else State.READY
        diagnostics.record(if (paused) CallDiagnostics.Event.PAUSED else CallDiagnostics.Event.RESUMED)
        output?.setPaused(paused)
    }

    @Synchronized fun interrupt() {
        if (state == State.IDLE || state == State.INTERRUPTED) return
        state = State.INTERRUPTED
        output?.stop()
    }

    @Synchronized fun detach(): SpeechOutput? {
        val player = output
        output = null
        capture = null
        state = State.IDLE
        return player
    }
}
