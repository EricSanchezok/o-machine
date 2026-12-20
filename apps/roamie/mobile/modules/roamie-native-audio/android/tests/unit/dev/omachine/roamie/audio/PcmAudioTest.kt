// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

package dev.omachine.roamie.audio

import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertTrue

class PcmAudioTest {
    @Test fun littleEndianFramesAreReusedAndClearedAfterTheRecording() {
        val frame = InputFrame()
        frame.samples[0] = 0x0123
        frame.samples[1] = Short.MIN_VALUE
        val bytes = frame.encoded()
        assertEquals(640, bytes.size)
        assertEquals(listOf<Byte>(0x23, 1, 0, -128), bytes.take(4))
        frame.samples[0] = -1
        assertEquals((-1).toByte(), frame.encoded().first())
        frame.clear()
        assertTrue(bytes.all { it.toInt() == 0 })
        assertTrue(frame.samples.all { it.toInt() == 0 })
    }

    @Test fun partialPlaybackFramesExcludeTheUnwrittenTail() {
        val samples = shortArrayOf(0, 0, Short.MAX_VALUE, Short.MIN_VALUE)
        assertEquals(0.0, playbackLevel(samples, 2))
        assertEquals(1.0, playbackLevel(samples, 4))
    }
}
