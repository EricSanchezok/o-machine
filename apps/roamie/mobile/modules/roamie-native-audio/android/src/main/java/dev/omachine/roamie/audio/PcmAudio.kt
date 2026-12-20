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

/** AudioRecord uses shorts. Supply exactly one little-endian frame to the native detector. */
internal class InputFrame {
    val samples = ShortArray(FRAME_SAMPLES)
    private val bytes = ByteBuffer.allocate(2 * FRAME_SAMPLES).order(ByteOrder.LITTLE_ENDIAN)
    private val words = bytes.asShortBuffer()

    fun encoded(): ByteArray {
        words.rewind()
        words.put(samples)
        return bytes.array()
    }

    fun clear() {
        samples.fill(0)
        bytes.array().fill(0)
    }
}

internal fun playbackLevel(frame: ShortArray, count: Int): Double {
    var energy = 0.0
    for (index in 0 until count) {
        val sample = frame[index].toDouble()
        energy += sample * sample
    }
    return (sqrt(energy / count.coerceAtLeast(1)) / 7200.0).coerceIn(0.0, 1.0)
}
