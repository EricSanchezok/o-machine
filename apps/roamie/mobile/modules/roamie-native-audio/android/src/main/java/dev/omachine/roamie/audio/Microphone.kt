// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

package dev.omachine.roamie.audio

import android.annotation.SuppressLint
import android.media.AudioFormat
import android.media.AudioRecord
import android.media.MediaRecorder
import android.media.audiofx.AcousticEchoCanceler
import android.media.audiofx.AudioEffect
import android.media.audiofx.NoiseSuppressor
import android.os.Build
import android.os.Process
import kotlin.concurrent.thread
import kotlinx.coroutines.delay

/** The caller owns permission and foreground checks. All samples remain on this worker. */
class Microphone private constructor(
    private val recorder: AudioRecord,
    private val effects: List<AudioEffect>,
    private val onFrame: (pcm: ByteArray, echoControlled: Boolean) -> Boolean,
    private val onFailure: () -> Unit,
) : AutoCloseable {
    @Volatile private var active = true
    private val echoControlled = effects.any { it is AcousticEchoCanceler && it.enabled }
    private val reader = thread(start = false, name = "Roamie microphone") {
        val input = InputFrame()
        val frame = input.samples
        try {
            Process.setThreadPriority(Process.THREAD_PRIORITY_AUDIO)
            var frames = 0
            while (active) {
                var position = 0
                while (position < frame.size && active) {
                    val count = recorder.read(frame, position, frame.size - position, AudioRecord.READ_BLOCKING)
                    if (count <= 0) {
                        if (active) onFailure()
                        return@thread
                    }
                    position += count
                }
                if (!active) break
                // A competing recorder can receive exclusive input while our reads
                // keep returning zeros. Do not leave an apparently live call hanging.
                if (Build.VERSION.SDK_INT >= 29 && ++frames % 25 == 0 &&
                    recorder.activeRecordingConfiguration?.isClientSilenced == true) {
                    if (active) onFailure()
                    break
                }
                if (!onFrame(input.encoded(), echoControlled)) break
            }
        } catch (_: Exception) {
            if (active) onFailure()
        } finally {
            input.clear()
            // Only this thread releases the hardware once read() and onFrame have
            // returned. A slow callback cannot race release or hold audio focus.
            silence()
            releaseHardware(recorder, effects)
        }
    }

    @Synchronized fun silence() {
        if (!active) return
        active = false
        runCatching { recorder.stop() }
    }

    /** A caller that will consume a captured wave must first observe the last frame. */
    fun stopAndAwait(): Boolean {
        silence()
        if (Thread.currentThread() === reader) return false
        return try {
            reader.join(750)
            !reader.isAlive
        } catch (_: InterruptedException) {
            Thread.currentThread().interrupt()
            false
        }
    }

    override fun close() {
        stopAndAwait()
    }

    companion object {
        private fun releaseHardware(recorder: AudioRecord, effects: List<AudioEffect>) {
            effects.forEach { effect -> runCatching { effect.release() } }
            runCatching { recorder.release() }
        }

        @SuppressLint("MissingPermission")
        suspend fun start(
            canStart: () -> Boolean,
            onFrame: (ByteArray, Boolean) -> Boolean,
            onFailure: () -> Unit,
        ): Microphone? {
            val minimum = AudioRecord.getMinBufferSize(INPUT_RATE, AudioFormat.CHANNEL_IN_MONO, AudioFormat.ENCODING_PCM_16BIT)
            check(minimum > 0)
            val builder = AudioRecord.Builder()
                .setAudioSource(MediaRecorder.AudioSource.VOICE_COMMUNICATION)
                .setAudioFormat(AudioFormat.Builder().setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                    .setSampleRate(INPUT_RATE).setChannelMask(AudioFormat.CHANNEL_IN_MONO).build())
                .setBufferSizeInBytes(maxOf(minimum * 2, FRAME_SAMPLES * 8))
            val recorder = try {
                builder.build()
            } catch (_: UnsupportedOperationException) {
                // Android can briefly refuse the same input just after release.
                // Allow two frame periods for the old stream to retire. Never
                // retry permission failures or start after a cancellation.
                if (!canStart()) return null
                delay(40)
                if (!canStart()) return null
                builder.build()
            }
            val effects = mutableListOf<AudioEffect>()
            try {
                check(recorder.state == AudioRecord.STATE_INITIALIZED)
                val id = recorder.audioSessionId
                if (AcousticEchoCanceler.isAvailable()) {
                    runCatching { AcousticEchoCanceler.create(id) }.getOrNull()?.let(effects::add)
                }
                if (NoiseSuppressor.isAvailable()) {
                    runCatching { NoiseSuppressor.create(id) }.getOrNull()?.let(effects::add)
                }
                effects.forEach { runCatching { it.enabled = true } }
                // Device construction and effects can block while a caller cancels.
                if (!canStart()) {
                    releaseHardware(recorder, effects)
                    return null
                }
                recorder.startRecording()
                check(recorder.recordingState == AudioRecord.RECORDSTATE_RECORDING)
                return Microphone(recorder, effects, onFrame, onFailure).also { it.reader.start() }
            } catch (error: Exception) {
                releaseHardware(recorder, effects)
                throw error
            }
        }
    }
}
