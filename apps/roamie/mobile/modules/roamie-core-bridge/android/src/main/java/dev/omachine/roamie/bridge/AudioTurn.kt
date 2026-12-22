// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

package dev.omachine.roamie.bridge

import dev.omachine.roamie.audio.Microphone
import dev.omachine.roamie.audio.SpeechOutput
import java.util.concurrent.atomic.AtomicBoolean
import kotlinx.coroutines.Job
import kotlinx.coroutines.async
import kotlinx.coroutines.coroutineScope
import uniffi.o_machine_roamie_ffi.CaptureObservation
import uniffi.o_machine_roamie_ffi.SpeechCapture
import uniffi.o_machine_roamie_ffi.SpeechReading
import uniffi.o_machine_roamie_ffi.VoiceAction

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
    operation: String?,
    val previewOwner: String? = null,
    val handsFree: Boolean = false,
) {
    val preview: Boolean get() = previewOwner != null
    val playbackClaimed = AtomicBoolean()
    var operation = operation
        private set
    var interrupted = false
    private var endRequested = false
    var capture: GuardedCapture<SpeechCapture>? = null
    @Volatile var observation: CaptureObservation? = null
    @Volatile var playing = false
    @Volatile var microphone: Microphone? = null
    @Volatile var output: SpeechOutput? = null
    @Volatile var work: Job? = null

    // A short interruption can end while Rust is assigning the new operation.
    // Send the terminal signal only after the recorder belongs to that operation.
    fun endCapture(): VoiceAction.SpeechEnded? {
        if (endRequested) return null
        endRequested = true
        if (interrupted) return null
        return VoiceAction.SpeechEnded(checkNotNull(operation))
    }

    fun adoptCapture(id: String): VoiceAction.SpeechEnded? {
        check(interrupted)
        operation = id
        interrupted = false
        return if (endRequested) VoiceAction.SpeechEnded(id) else null
    }

    fun silence() {
        work?.cancel()
        output?.stop()
        microphone?.silence()
    }
}

/** At most one part ahead of the device. An interruption also cancels the in-flight request. */
internal suspend fun playReading(reading: SpeechReading, output: SpeechOutput) = coroutineScope {
    val count = reading.partCount()
    var part = async { reading.synthesizePart(0u) }
    for (index in 0u until count) {
        val audio = part.await()
        if (index + 1u < count) part = async { reading.synthesizePart(index + 1u) }
        output.play(audio)
    }
    output.drain()
}
