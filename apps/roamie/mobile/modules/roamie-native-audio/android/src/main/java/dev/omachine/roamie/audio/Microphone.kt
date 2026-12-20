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
import android.os.Process
import java.util.concurrent.atomic.AtomicBoolean
import kotlin.concurrent.thread

/** The caller owns permission and foreground checks. All samples remain on this worker. */
class Microphone private constructor(
    private val recorder: AudioRecord,
    private val effects: List<AudioEffect>,
    private val onFrame: (pcm: ByteArray, echoControlled: Boolean) -> Boolean,
    private val onFailure: () -> Unit,
) : AutoCloseable {
    private val active = AtomicBoolean(true)
    private val closed = AtomicBoolean(false)
    private val echoControlled = effects.any { it is AcousticEchoCanceler && it.enabled }
    private val reader = thread(start = false, name = "Roamie microphone") {
        Process.setThreadPriority(Process.THREAD_PRIORITY_AUDIO)
        val input = InputFrame()
        val frame = input.samples
        try {
            while (active.get()) {
                var position = 0
                while (position < frame.size && active.get()) {
                    val count = recorder.read(frame, position, frame.size - position, AudioRecord.READ_BLOCKING)
                    if (count <= 0) {
                        if (active.get()) onFailure()
                        return@thread
                    }
                    position += count
                }
                if (!active.get()) break
                if (!onFrame(input.encoded(), echoControlled)) break
            }
        } catch (_: Exception) {
            if (active.get()) onFailure()
        } finally {
            input.clear()
        }
    }

    fun silence() {
        if (active.compareAndSet(true, false)) runCatching { recorder.stop() }
    }

    override fun close() {
        silence()
        if (closed.compareAndSet(false, true)) {
            reader.join(750)
            effects.forEach { it.release() }
            recorder.release()
            check(!reader.isAlive)
        }
    }

    companion object {
        @SuppressLint("MissingPermission")
        fun start(onFrame: (ByteArray, Boolean) -> Boolean, onFailure: () -> Unit): Microphone {
            val minimum = AudioRecord.getMinBufferSize(INPUT_RATE, AudioFormat.CHANNEL_IN_MONO, AudioFormat.ENCODING_PCM_16BIT)
            check(minimum > 0)
            val recorder = AudioRecord.Builder()
                .setAudioSource(MediaRecorder.AudioSource.VOICE_COMMUNICATION)
                .setAudioFormat(AudioFormat.Builder().setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                    .setSampleRate(INPUT_RATE).setChannelMask(AudioFormat.CHANNEL_IN_MONO).build())
                .setBufferSizeInBytes(maxOf(minimum * 2, FRAME_SAMPLES * 8))
                .build()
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
                recorder.startRecording()
                check(recorder.recordingState == AudioRecord.RECORDSTATE_RECORDING)
                return Microphone(recorder, effects, onFrame, onFailure).also { it.reader.start() }
            } catch (error: Exception) {
                effects.forEach { it.release() }
                recorder.release()
                throw error
            }
        }
    }
}
