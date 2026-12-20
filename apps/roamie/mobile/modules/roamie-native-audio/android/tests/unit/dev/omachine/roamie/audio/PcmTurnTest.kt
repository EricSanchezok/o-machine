// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

package dev.omachine.roamie.audio

import java.nio.ByteBuffer
import java.nio.ByteOrder
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFails
import kotlin.test.assertTrue

class PcmTurnTest {
    private val quiet = ShortArray(FRAME_SAMPLES)
    private val speech = ShortArray(FRAME_SAMPLES) { if (it % 2 == 0) 3100 else -3100 }

    @Test fun interruptionKeepsTheLeadingSoundAndEndsOnce() {
        val turn = PcmTurn(CaptureMode.BARGE_IN, true)
        repeat(80) { assertEquals(SpeechSignal.NONE, turn.accept(quiet)) }
        val prefix = ShortArray(FRAME_SAMPLES) { 240 }
        turn.accept(prefix)
        repeat(2) { assertEquals(SpeechSignal.NONE, turn.accept(speech)) }
        assertEquals(SpeechSignal.START, turn.accept(speech))
        repeat(10) { assertEquals(SpeechSignal.NONE, turn.accept(speech)) }
        repeat(31) { assertEquals(SpeechSignal.NONE, turn.accept(quiet)) }
        assertEquals(SpeechSignal.END, turn.accept(quiet))
        assertEquals(SpeechSignal.NONE, turn.accept(speech))
        val wave = ByteBuffer.wrap(turn.wave()).order(ByteOrder.LITTLE_ENDIAN)
        assertEquals(INPUT_RATE, wave.getInt(24))
        assertEquals(wave.capacity() - 44, wave.getInt(40))
        assertEquals(54 * FRAME_SAMPLES * 2, wave.getInt(40))
        assertEquals(240, wave.getShort(44 + 8 * FRAME_SAMPLES * 2).toInt())
        assertEquals(3100, wave.getShort(44 + 9 * FRAME_SAMPLES * 2).toInt())
        turn.clear()
        assertFails { turn.wave() }
    }

    @Test fun heldRecordingsNeverAutoSubmitOrTruncate() {
        val turn = PcmTurn(CaptureMode.HOLD, false)
        repeat(3) { turn.accept(speech) }
        repeat(1497) { assertEquals(SpeechSignal.NONE, turn.accept(quiet)) }
        assertEquals(SpeechSignal.TOO_LONG, turn.accept(speech))
    }

    @Test fun isolatedTapsAndLowSpeakerLeakageDoNotStartATurn() {
        val turn = PcmTurn(CaptureMode.BARGE_IN, false)
        val echo = ShortArray(FRAME_SAMPLES) { 820 }
        repeat(100) {
            assertEquals(SpeechSignal.NONE, turn.accept(speech))
            assertEquals(SpeechSignal.NONE, turn.accept(echo))
        }
        assertFails { turn.wave() }
    }

    @Test fun handsFreeSilenceTimesOutWithoutARecording() {
        val turn = PcmTurn(CaptureMode.HANDS_FREE, true)
        repeat(749) { assertEquals(SpeechSignal.NONE, turn.accept(quiet)) }
        assertEquals(SpeechSignal.TIMEOUT, turn.accept(quiet))
        assertFails { turn.wave() }
        assertTrue(meter(rms(speech)) in 0.1..1.0)
    }
}
