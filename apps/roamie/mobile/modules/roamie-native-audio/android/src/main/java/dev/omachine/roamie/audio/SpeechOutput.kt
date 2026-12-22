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
class SpeechOutput(private val onMeter: (Double) -> Unit) : AutoCloseable {
    private val track = AudioTrack.Builder()
        .setAudioAttributes(speechAttributes())
        .setAudioFormat(AudioFormat.Builder().setEncoding(AudioFormat.ENCODING_PCM_16BIT)
            .setSampleRate(OUTPUT_RATE).setChannelMask(AudioFormat.CHANNEL_OUT_MONO).build())
        .setTransferMode(AudioTrack.MODE_STREAM)
        .setBufferSizeInBytes(maxOf(OUTPUT_RATE / 5, AudioTrack.getMinBufferSize(
            OUTPUT_RATE, AudioFormat.CHANNEL_OUT_MONO, AudioFormat.ENCODING_PCM_16BIT)))
        .build()
    @Volatile private var stopped = false
    private var submitted = 0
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
                if (track.playState != AudioTrack.PLAYSTATE_PLAYING) track.play()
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
                        val size = track.write(frame, position, count - position, AudioTrack.WRITE_NON_BLOCKING)
                        check(size >= 0) { "Playback unavailable" }
                        submitted += size
                        size
                    }
                    if (written == 0) delay(4)
                    position += written
                }
                if (++frames % 3 == 0 && !stopped) onMeter(playbackLevel(frame, count))
            }
        } finally {
            frame.fill(0)
            wave.fill(0)
        }
    }

    suspend fun drain() {
        val until = SystemClock.elapsedRealtime() + 2_000
        while (synchronized(this) { !stopped && track.playbackHeadPosition < submitted }) {
            check(SystemClock.elapsedRealtime() < until)
            delay(8)
        }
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

internal fun speechAttributes(): AudioAttributes = AudioAttributes.Builder()
    .setUsage(AudioAttributes.USAGE_VOICE_COMMUNICATION)
    .setContentType(AudioAttributes.CONTENT_TYPE_SPEECH)
    .build()
