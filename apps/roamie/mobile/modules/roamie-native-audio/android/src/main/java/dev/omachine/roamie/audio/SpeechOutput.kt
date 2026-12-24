// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

package dev.omachine.roamie.audio

import android.media.AudioAttributes
import android.media.AudioFormat
import android.media.AudioTrack
import android.os.SystemClock
import java.nio.ByteBuffer
import java.nio.ByteOrder
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.delay
import kotlinx.coroutines.ensureActive

/** Streams consecutive validated PCM16 waves onto one output and drains it before advancing a turn. */
class SpeechOutput(forCall: Boolean, private val onMeter: (Double) -> Unit) : AutoCloseable {
    private val track = AudioTrack.Builder()
        .setAudioAttributes(speechAttributes(forCall))
        .setAudioFormat(AudioFormat.Builder().setEncoding(AudioFormat.ENCODING_PCM_16BIT)
            .setSampleRate(OUTPUT_RATE).setChannelMask(AudioFormat.CHANNEL_OUT_MONO).build())
        .setTransferMode(AudioTrack.MODE_STREAM)
        .setBufferSizeInBytes(maxOf(OUTPUT_RATE / 5, AudioTrack.getMinBufferSize(
            OUTPUT_RATE, AudioFormat.CHANNEL_OUT_MONO, AudioFormat.ENCODING_PCM_16BIT)))
        .build()
    @Volatile private var stopped = false
    private var submitted = 0
    private var started = false
    private var paused = false
    private var closed = false

    suspend fun play(wave: ByteArray) {
        val frame = ShortArray(OUTPUT_RATE / 50)
        try {
            val data = ByteBuffer.wrap(wave).order(ByteOrder.LITTLE_ENDIAN)
            require(wave.size > 44 && data.getInt(24) == OUTPUT_RATE && data.getInt(40) == wave.size - 44)
            data.position(44)
            val samples = data.asShortBuffer()
            var frames = 0
            synchronized(this) {
                if (stopped) return
                if (!started && !paused) track.play()
                started = true
            }
            while (samples.hasRemaining() && !stopped) {
                currentCoroutineContext().ensureActive()
                val count = minOf(samples.remaining(), frame.size)
                samples.get(frame, 0, count)
                var position = 0
                while (position < count) {
                    // One non-blocking write per lock. Never delay, call the meter or
                    // wait for playback while holding the lock needed for barge-in.
                    val written = synchronized(this) {
                        if (stopped) return
                        if (paused) return@synchronized 0
                        val size = track.write(frame, position, count - position, AudioTrack.WRITE_NON_BLOCKING)
                        check(size >= 0) { "Playback unavailable" }
                        submitted += size
                        size
                    }
                    if (written == 0) delay(4)
                    position += written
                }
                if ((++frames == 1 || frames % 3 == 0) && !stopped) onMeter(playbackLevel(frame, count))
            }
        } finally {
            frame.fill(0)
            wave.fill(0)
        }
    }

    suspend fun drain() {
        var deadline = SystemClock.elapsedRealtime() + 2_000
        while (true) {
            synchronized(this) {
                if (stopped || (!paused && track.playbackHeadPosition >= submitted)) return
                val now = SystemClock.elapsedRealtime()
                if (paused) deadline = now + 2_000
                check(now < deadline)
            }
            delay(8)
        }
    }

    /** Preserve the queue and the exact playback head through a tentative interruption. */
    @Synchronized fun setPaused(value: Boolean) {
        if (stopped || paused == value) return
        paused = value
        if (!started) return
        if (value) track.pause() else track.play()
    }

    /** Safe to call from the microphone thread before scheduling the Rust transition. */
    @Synchronized fun stop() {
        if (stopped) return
        stopped = true
        runCatching { track.pause() }
        runCatching { track.flush() }
    }

    @Synchronized override fun close() {
        if (closed) return
        stop()
        closed = true
        track.release()
    }
}

internal fun speechAttributes(forCall: Boolean): AudioAttributes = AudioAttributes.Builder()
    .setUsage(if (forCall) AudioAttributes.USAGE_VOICE_COMMUNICATION else AudioAttributes.USAGE_MEDIA)
    .setContentType(AudioAttributes.CONTENT_TYPE_SPEECH)
    .build()
