// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

package dev.omachine.roamie.audio

import android.media.AudioAttributes
import android.media.AudioFormat
import android.media.AudioRouting
import android.media.AudioTrack
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.util.concurrent.atomic.AtomicBoolean
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.delay
import kotlinx.coroutines.ensureActive

/** Streams consecutive validated PCM16 waves onto one output and drains it before advancing a turn. */
class SpeechOutput(
    private val callRoutes: AudioRoutes? = null,
    private val onOutput: (String) -> Unit = {},
    private val onStart: ((SpeechOutput) -> Unit)? = null,
    private val onMeter: (Double) -> Unit,
) : AutoCloseable {
    private val track = AudioTrack.Builder()
        .setAudioAttributes(speechAttributes(callRoutes != null))
        .setAudioFormat(AudioFormat.Builder().setEncoding(AudioFormat.ENCODING_PCM_16BIT)
            .setSampleRate(OUTPUT_RATE).setChannelMask(AudioFormat.CHANNEL_OUT_MONO).build())
        .setTransferMode(AudioTrack.MODE_STREAM)
        .setBufferSizeInBytes(maxOf(OUTPUT_RATE / 5, AudioTrack.getMinBufferSize(
            OUTPUT_RATE, AudioFormat.CHANNEL_OUT_MONO, AudioFormat.ENCODING_PCM_16BIT)))
        .build()
    @Volatile private var stopped = false
    private var submitted = 0
    @Volatile private var started = false
    @Volatile private var paused = false
    private var closed = false
    private val routeChanged = AtomicBoolean(true)
    private var verifiedRevision = -1L
    private val routeListener = AudioRouting.OnRoutingChangedListener { routeChanged.set(true) }

    init {
        if (callRoutes != null) track.addOnRoutingChangedListener(routeListener, Handler(Looper.getMainLooper()))
    }

    private fun needsRouteCheck() =
        callRoutes != null && (routeChanged.get() || verifiedRevision != callRoutes.revision)

    /** Only a playing track reports the actual device. Hold samples during
     * asynchronous route changes without blocking the microphone or UI. */
    private suspend fun verifyRoute(routes: AudioRoutes) {
        val deadline = SystemClock.elapsedRealtime() + 2_000
        while (true) {
            val revision = routes.revision
            // Only touch the track under its lifetime lock. AudioManager queries
            // may block during a switch and must run after releasing that lock.
            val devices = synchronized(this) {
                ensureOpen()
                if (paused) return
                routeChanged.set(false)
                if (Build.VERSION.SDK_INT >= 36) track.routedDevices else listOfNotNull(track.routedDevice)
            }
            val actual = try {
                routes.playbackRoute(devices, revision)
            } catch (error: CallOutputLost) {
                synchronized(this) {
                    ensureOpen()
                    if (paused) return
                    throw error
                }
            }
            synchronized(this) {
                ensureOpen()
                if (paused) return
                if (actual.accepted && revision == routes.revision && !routeChanged.get()) {
                    verifiedRevision = revision
                } else if (SystemClock.elapsedRealtime() >= deadline) {
                    throw CallOutputLost()
                }
            }
            if (!needsRouteCheck()) {
                onOutput(actual.name)
                return
            }
            delay(40)
        }
    }

    fun ensureOpen() {
        if (stopped) throw CancellationException("Playback interrupted")
    }

    suspend fun play(wave: ByteArray) {
        val frame = ShortArray(OUTPUT_RATE / 50)
        try {
            val data = ByteBuffer.wrap(wave).order(ByteOrder.LITTLE_ENDIAN)
            require(wave.size > 44 && data.getInt(24) == OUTPUT_RATE && data.getInt(40) == wave.size - 44)
            data.position(44)
            val samples = data.asShortBuffer()
            var frames = 0
            synchronized(this) {
                ensureOpen()
                if (!started && !paused) track.play()
                started = true
            }
            while (samples.hasRemaining()) {
                currentCoroutineContext().ensureActive()
                val count = minOf(samples.remaining(), frame.size)
                samples.get(frame, 0, count)
                var position = 0
                var blockedSince = 0L
                while (position < count) {
                    if (!paused && needsRouteCheck()) {
                        verifyRoute(checkNotNull(callRoutes))
                        blockedSince = 0L
                    }
                    // One non-blocking write per lock. Never delay, call the meter or
                    // wait for playback while holding the lock needed for barge-in.
                    val written = synchronized(this) {
                        ensureOpen()
                        if (paused || needsRouteCheck()) return@synchronized 0
                        val size = track.write(frame, position, count - position, AudioTrack.WRITE_NON_BLOCKING)
                        check(size >= 0) { "Playback unavailable" }
                        submitted += size
                        size
                    }
                    if (written == 0) {
                        val now = SystemClock.elapsedRealtime()
                        if (paused || needsRouteCheck() || blockedSince == 0L) blockedSince = now
                        check(now - blockedSince < 2_000) { "Playback stalled" }
                        delay(4)
                    } else {
                        // Arm echo protection at the first accepted sample, outside
                        // the track lock and independently of UI meter delivery.
                        if (submitted == written) onStart?.invoke(this)
                        blockedSince = 0L
                        position += written
                    }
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
            if (!paused && started && needsRouteCheck()) {
                verifyRoute(checkNotNull(callRoutes))
                deadline = SystemClock.elapsedRealtime() + 2_000
            }
            synchronized(this) {
                ensureOpen()
                if (!paused && track.playbackHeadPosition >= submitted) return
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
        if (value) track.pause() else {
            routeChanged.set(true)
            track.play()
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
        if (callRoutes != null) track.removeOnRoutingChangedListener(routeListener)
        track.release()
    }
}

internal fun speechAttributes(forCall: Boolean): AudioAttributes = AudioAttributes.Builder()
    .setUsage(if (forCall) AudioAttributes.USAGE_VOICE_COMMUNICATION else AudioAttributes.USAGE_MEDIA)
    .setContentType(AudioAttributes.CONTENT_TYPE_SPEECH)
    .build()
