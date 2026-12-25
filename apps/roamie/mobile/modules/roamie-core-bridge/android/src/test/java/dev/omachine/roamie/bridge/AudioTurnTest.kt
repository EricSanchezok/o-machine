// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

package dev.omachine.roamie.bridge

import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger
import kotlin.concurrent.thread
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertFalse
import kotlin.test.assertNull
import kotlin.test.assertTrue
import uniffi.o_machine_roamie_ffi.VoiceAction

class AudioTurnTest {
    @Test fun aShortInterruptionEndsOnceOnTheNewOperation() {
        val turn = AudioTurn("session", "playback")
        turn.awaitingCapture = true
        assertNull(turn.endSpeech())
        assertEquals(listOf(VoiceAction.SpeechEnded("recording")), turn.adoptCapture("recording"))
        assertNull(turn.endSpeech())
        assertFailsWith<IllegalStateException> { turn.adoptCapture("another") }
    }

    @Test fun aLongInterruptionEndsAfterAdoption() {
        val turn = AudioTurn("session", "playback")
        turn.awaitingCapture = true
        assertTrue(turn.adoptCapture("recording").isEmpty())
        assertEquals("recording", turn.endSpeech()?.operationId)
        assertNull(turn.endSpeech())
    }

    @Test fun anAnswerDuringNaturalHandoffStartsAndEndsOnTheNewOperation() {
        val turn = AudioTurn("session", "playback", handsFree = true)
        turn.awaitingCapture = true
        assertNull(turn.startSpeech())
        assertNull(turn.endSpeech())
        assertEquals(
            listOf(VoiceAction.SpeechDetected("next"), VoiceAction.SpeechEnded("next")),
            turn.adoptCapture("next"),
        )
        assertNull(turn.endSpeech())
    }

    @Test fun anAnswerAfterHandoffUsesTheNewOperationImmediately() {
        val turn = AudioTurn("session", "playback", handsFree = true)
        turn.awaitingCapture = true
        assertTrue(turn.adoptCapture("next").isEmpty())
        assertEquals("next", turn.startSpeech()?.operationId)
        assertEquals("next", turn.endSpeech()?.operationId)
    }

    @Test fun aNormalRecordingEndsWithoutPlayback() {
        val turn = AudioTurn("session", "recording")
        assertEquals("recording", turn.endSpeech()?.operationId)
        assertNull(turn.endSpeech())
    }

    @Test fun guardedCaptureNeverInvokesFramesAfterCloseUnderConcurrentReader() {
        val closed = AtomicBoolean(false)
        val useAfterClose = AtomicBoolean(false)
        val accepted = AtomicInteger(0)
        val firstFrame = CountDownLatch(1)
        val handle = object : AutoCloseable {
            fun accept(): Int {
                if (closed.get()) useAfterClose.set(true)
                return accepted.incrementAndGet()
            }

            override fun close() {
                closed.set(true)
            }
        }
        val guarded = GuardedCapture(handle)
        val reader = thread(start = true) {
            while (true) {
                val count = guarded.useIfOpen { it.accept() } ?: break
                if (count == 1) firstFrame.countDown()
            }
        }
        assertTrue(firstFrame.await(3, TimeUnit.SECONDS))
        guarded.close()
        reader.join(3_000)
        assertFalse(reader.isAlive)
        assertTrue(closed.get())
        assertFalse(useAfterClose.get())
        assertNull(guarded.useIfOpen { it.accept() })
        assertFailsWith<HostFailure> { guarded.finishAndClose { it.accept() } }
    }
}
