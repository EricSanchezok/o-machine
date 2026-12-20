// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

package dev.omachine.roamie.audio

import java.nio.ByteBuffer
import java.nio.ByteOrder
import kotlin.math.sqrt

internal const val INPUT_RATE = 16_000
internal const val OUTPUT_RATE = 24_000
internal const val FRAME_SAMPLES = INPUT_RATE / 50
private const val MAX_FRAMES = 30 * 50
private const val PRE_ROLL_FRAMES = 12
private const val SILENCE_FRAMES = 32
private const val ATTACK_FRAMES = 3
private const val LISTEN_TIMEOUT_FRAMES = 15 * 50

enum class CaptureMode { HOLD, HANDS_FREE, BARGE_IN }
enum class SpeechSignal { NONE, START, END, TIMEOUT, TOO_LONG, FAILED }

/**
 * One 20 ms frame at a time. Keep 240 ms locally while listening, including the
 * frames that qualified speech. Playback monitoring never stores the full reply.
 */
class PcmTurn(private val mode: CaptureMode, private val echoControlled: Boolean) {
    private val lead = Array(PRE_ROLL_FRAMES) { ShortArray(FRAME_SAMPLES) }
    private var framesHeard = 0
    private var framesSaved = 0
    private var floor = 140.0
    private var attack = 0
    private var silence = 0
    private var started = false
    private var finished = false
    private var samples: ShortArray? = null

    fun accept(frame: ShortArray, rms: Double = rms(frame)): SpeechSignal {
        require(frame.size == FRAME_SAMPLES)
        if (finished) return SpeechSignal.NONE
        if (mode == CaptureMode.HOLD || started) {
            if (framesSaved == MAX_FRAMES) return finish(SpeechSignal.TOO_LONG)
            save(frame)
        }
        framesHeard++
        if (!started) {
            if (mode != CaptureMode.HOLD) frame.copyInto(lead[(framesHeard - 1) % lead.size])
            val minimum = when {
                mode != CaptureMode.BARGE_IN -> 420.0
                echoControlled -> 780.0
                else -> 1_500.0
            }
            if (rms >= maxOf(minimum, floor * 3)) {
                attack++
            } else {
                attack = 0
                floor = (floor * .95 + rms * .05).coerceIn(60.0, 650.0)
            }
            if (attack >= ATTACK_FRAMES) {
                started = true
                if (mode != CaptureMode.HOLD) {
                    val first = maxOf(0, framesHeard - lead.size)
                    for (i in first until framesHeard) save(lead[i % lead.size])
                    lead.forEach { it.fill(0) }
                }
                return SpeechSignal.START
            }
            if (mode == CaptureMode.HANDS_FREE && framesHeard >= LISTEN_TIMEOUT_FRAMES) {
                return finish(SpeechSignal.TIMEOUT)
            }
        } else if (mode != CaptureMode.HOLD) {
            silence = if (rms < maxOf(260.0, floor * 1.8)) silence + 1 else 0
            if (silence >= SILENCE_FRAMES) return finish(SpeechSignal.END)
        }
        return SpeechSignal.NONE
    }

    private fun save(frame: ShortArray) {
        val output = samples ?: ShortArray(MAX_FRAMES * FRAME_SAMPLES).also { samples = it }
        frame.copyInto(output, framesSaved * FRAME_SAMPLES)
        framesSaved++
    }

    private fun finish(signal: SpeechSignal): SpeechSignal {
        finished = true
        return signal
    }

    fun wave(): ByteArray {
        val count = framesSaved * FRAME_SAMPLES
        require(count >= INPUT_RATE / 10)
        val output = ByteBuffer.allocate(44 + 2 * count).order(ByteOrder.LITTLE_ENDIAN)
        output.put("RIFF".toByteArray()).putInt(36 + 2 * count)
        output.put("WAVEfmt ".toByteArray()).putInt(16).putShort(1).putShort(1)
        output.putInt(INPUT_RATE).putInt(INPUT_RATE * 2).putShort(2).putShort(16)
        output.put("data".toByteArray()).putInt(2 * count)
        output.asShortBuffer().put(checkNotNull(samples), 0, count)
        return output.array()
    }

    fun clear() {
        finished = true
        lead.forEach { it.fill(0) }
        samples?.fill(0)
        samples = null
    }
}

internal fun rms(frame: ShortArray, count: Int = frame.size): Double {
    var energy = 0.0
    for (i in 0 until count) {
        val value = frame[i].toDouble()
        energy += value * value
    }
    return sqrt(energy / count.coerceAtLeast(1))
}

internal fun meter(rms: Double) = (rms / 7200.0).coerceIn(0.0, 1.0)
