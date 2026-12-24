// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

package dev.omachine.roamie.bridge

import dev.omachine.roamie.audio.Microphone
import dev.omachine.roamie.audio.SpeechOutput
import kotlinx.coroutines.Job
import kotlinx.coroutines.async
import kotlinx.coroutines.coroutineScope
import uniffi.o_machine_roamie_ffi.CaptureObservation
import uniffi.o_machine_roamie_ffi.SpeechCapture
import uniffi.o_machine_roamie_ffi.SpeechReading

/** Serializes audio-thread frame ingestion against coordinator finish/close,
 * preventing use-after-close if the microphone reader outlives stopAndAwait(). */
internal class GuardedCapture<T : AutoCloseable>(private val handle: T) : AutoCloseable {
    private val lock = Any()
    private var closed = false

    fun <R> useIfOpen(action: (T) -> R): R? = synchronized(lock) {
        if (closed) null else action(handle)
    }

    fun <R> finishAndClose(action: (T) -> R): R = synchronized(lock) {
        if (closed) throw HostFailure("audio_failure")
        closed = true
        handle.use(action)
    }

    override fun close() = synchronized(lock) {
        if (closed) return
        closed = true
        handle.close()
    }
}

internal class AudioTurn(
    val generation: String,
    val operation: String?,
    val previewOwner: String? = null,
    val handsFree: Boolean = false,
    val recordingId: String? = null,
) {
    val preview: Boolean get() = previewOwner != null
    @Volatile var playback: String? = null
    @Volatile var capture: GuardedCapture<SpeechCapture>? = null
    @Volatile var observation: CaptureObservation? = null
    @Volatile var playing = false
    @Volatile var silenced = false
        private set
    @Volatile var microphone: Microphone? = null
    @Volatile var output: SpeechOutput? = null
    @Volatile var work: Job? = null

    fun stopPlayback() {
        playback = null
        playing = false
        work?.cancel()
        output?.close()
        output = null
        capture?.useIfOpen { it.playbackFinished() }
    }

    fun silence() {
        silenced = true
        capture?.useIfOpen { it.discard() }
        work?.cancel()
        output?.stop()
        microphone?.silence()
    }
}

/** Fetch one block ahead. Cancelling the turn cancels the in-flight pull. */
internal suspend fun playReading(reading: SpeechReading, output: SpeechOutput) = coroutineScope {
    var audio = reading.nextWave()
    while (audio != null) {
        val next = async { reading.nextWave() }
        output.play(audio)
        audio = next.await()
    }
    output.drain()
}
