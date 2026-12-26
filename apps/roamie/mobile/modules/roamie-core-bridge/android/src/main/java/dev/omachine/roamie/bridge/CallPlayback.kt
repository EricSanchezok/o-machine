// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

package dev.omachine.roamie.bridge

import dev.omachine.roamie.audio.SpeechOutput
import kotlinx.coroutines.Job
import uniffi.o_machine_roamie_ffi.SpeechCapture

/**
 * The microphone can pause, resume or interrupt while AudioTrack is still being built.
 * Publish a player and apply the latest decision under the same lock. Construction,
 * network reads, draining and releasing hardware stay outside it.
 */
internal class CallPlayback(private val diagnostics: CallDiagnostics) {
    private enum class State { IDLE, READY, PAUSED, INTERRUPTED }

    private var state = State.IDLE
    private var writer: Job? = null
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

    @Synchronized fun attach(player: SpeechOutput, writer: Job): Boolean {
        if (state == State.IDLE || state == State.INTERRUPTED || output != null) return false
        player.setPaused(state == State.PAUSED)
        this.writer = writer
        output = player
        return true
    }

    @Synchronized fun started(player: SpeechOutput) {
        if (output !== player || state == State.INTERRUPTED) return
        capture?.useIfOpen { it.playbackStarted() }
        diagnostics.record(CallDiagnostics.Event.PLAYING)
    }

    @Synchronized fun setPaused(paused: Boolean): Boolean {
        if (state == State.IDLE || state == State.INTERRUPTED) return false
        val next = if (paused) State.PAUSED else State.READY
        if (state == next) return false
        state = next
        diagnostics.record(if (paused) CallDiagnostics.Event.PAUSED else CallDiagnostics.Event.RESUMED)
        output?.setPaused(paused)
        return true
    }

    fun interrupt() {
        val reading = synchronized(this) {
            if (state == State.IDLE || state == State.INTERRUPTED) return
            state = State.INTERRUPTED
            output?.stop()
            writer
        }
        // Stop lookahead even if the coordinator is busy handling an earlier signal.
        reading?.cancel()
    }

    @Synchronized fun detach(): SpeechOutput? {
        val player = output
        output = null
        writer = null
        capture?.useIfOpen { it.playbackFinished() }
        capture = null
        state = State.IDLE
        return player
    }
}
