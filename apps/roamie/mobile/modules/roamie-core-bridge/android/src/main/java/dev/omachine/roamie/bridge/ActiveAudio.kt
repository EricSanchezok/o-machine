// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

package dev.omachine.roamie.bridge

import dev.omachine.roamie.audio.Microphone
import dev.omachine.roamie.audio.SpeechOutput
import java.util.concurrent.atomic.AtomicReference
import kotlinx.coroutines.Job
import kotlinx.coroutines.async
import kotlinx.coroutines.coroutineScope
import uniffi.o_machine_roamie_ffi.CaptureObservation
import uniffi.o_machine_roamie_ffi.SpeechCapture
import uniffi.o_machine_roamie_ffi.SpeechReading

internal enum class CallPhase {
    IDLE,
    STARTING,
    ACTIVE,
    MUTED,
}

/** Serializes audio-thread frame ingestion against coordinator finish/close,
 * preventing use-after-close if the microphone reader outlives stopAndAwait(). */
internal class GuardedCapture<T : AutoCloseable>(private val handle: T) : AutoCloseable {
    private val lock = Any()
    private var closed = false

    fun <R> useIfOpen(action: (T) -> R): R? = synchronized(lock) {
        if (closed) null else action(handle)
    }

    fun <R> finishAndClose(action: (T) -> R): R = synchronized(lock) {
        if (closed) throw HostFailure(HostFailureCode.AUDIO_FAILURE)
        closed = true
        handle.use(action)
    }

    override fun close() = synchronized(lock) {
        if (closed) return
        closed = true
        handle.close()
    }
}

internal sealed class ActiveAudio(val generation: String) {
    @Volatile var silenced = false
        protected set

    abstract val failureOperation: String?
    open val isHandsFree: Boolean get() = false
    open val isPreview: Boolean get() = false
    open val previewOwner: String? get() = null
    open val recordingId: String? get() = null
    open val observation: CaptureObservation? get() = null
    open val playing: Boolean get() = false

    abstract fun silence()
    abstract fun closeHardware()

    class HandsFreeCall(
        generation: String,
        val captureOperation: String,
    ) : ActiveAudio(generation) {
        override val failureOperation: String get() = captureOperation
        override val isHandsFree: Boolean get() = true
        var capture: GuardedCapture<SpeechCapture>? = null
        var microphone: Microphone? = null
        private val outputRef = AtomicReference<SpeechOutput?>(null)
        override var observation: CaptureObservation? = null
        override var playing = false
        var recognitionOperation: String? = null
        var recognitionJob: Job? = null
        var playbackOperation: String? = null
        var playbackJob: Job? = null

        var output: SpeechOutput?
            get() = outputRef.get()
            set(value) { outputRef.set(value) }

        /** Lock-free read for immediate barge-in pause/stop on the audio thread. */
        fun currentOutput(): SpeechOutput? = outputRef.get()

        fun cancelPlayback() {
            playbackOperation = null
            playing = false
            playbackJob?.cancel()
            playbackJob = null
            outputRef.getAndSet(null)?.close()
            capture?.useIfOpen { it.playbackFinished() }
        }

        /** Transfer active playback ownership when `StopCapture` retires only the mic. */
        fun detachToManualPlayback(): ManualPlayback? {
            val op = playbackOperation ?: return null
            val currentJob = playbackJob ?: return null
            val currentOutput = outputRef.getAndSet(null)
            val wasPlaying = playing
            playbackOperation = null
            playbackJob = null
            playing = false
            recognitionJob?.cancel()
            recognitionJob = null
            recognitionOperation = null
            runCatching { microphone?.close() }
            microphone = null
            runCatching { capture?.close() }
            capture = null
            observation = null
            return ManualPlayback(
                generation = generation,
                operation = op,
                initialOutput = currentOutput,
                initialPlaying = wasPlaying,
                initialJob = currentJob,
            )
        }

        override fun silence() {
            silenced = true
            capture?.useIfOpen { it.discard() }
            recognitionJob?.cancel()
            playbackJob?.cancel()
            outputRef.get()?.stop()
            microphone?.silence()
        }

        override fun closeHardware() {
            recognitionJob = null
            recognitionOperation = null
            playbackJob = null
            playbackOperation = null
            playing = false
            runCatching { microphone?.close() }
            microphone = null
            runCatching { capture?.close() }
            capture = null
            runCatching { outputRef.getAndSet(null)?.close() }
        }
    }

    class HoldRecording(
        generation: String,
        val operation: String,
        override val recordingId: String,
    ) : ActiveAudio(generation) {
        override val failureOperation: String get() = operation
        var capture: GuardedCapture<SpeechCapture>? = null
        var microphone: Microphone? = null
        override var observation: CaptureObservation? = null
        var workJob: Job? = null

        override fun silence() {
            silenced = true
            capture?.useIfOpen { it.discard() }
            workJob?.cancel()
            microphone?.silence()
        }

        override fun closeHardware() {
            workJob = null
            runCatching { microphone?.close() }
            microphone = null
            runCatching { capture?.close() }
            capture = null
        }
    }

    class ManualPlayback(
        generation: String,
        val operation: String,
        initialOutput: SpeechOutput? = null,
        initialPlaying: Boolean = false,
        initialJob: Job? = null,
    ) : ActiveAudio(generation) {
        override val failureOperation: String get() = operation
        var output: SpeechOutput? = initialOutput
        override var playing = initialPlaying
        var workJob: Job? = initialJob

        override fun silence() {
            silenced = true
            workJob?.cancel()
            output?.stop()
        }

        override fun closeHardware() {
            workJob = null
            playing = false
            runCatching { output?.close() }
            output = null
        }
    }

    class VoicePreview(
        generation: String,
        override val previewOwner: String,
    ) : ActiveAudio(generation) {
        override val failureOperation: String? get() = null
        override val isPreview: Boolean get() = true
        var output: SpeechOutput? = null
        override var playing = false
        var workJob: Job? = null

        override fun silence() {
            silenced = true
            workJob?.cancel()
            output?.stop()
        }

        override fun closeHardware() {
            workJob = null
            playing = false
            runCatching { output?.close() }
            output = null
        }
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
