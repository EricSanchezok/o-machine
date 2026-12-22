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

class AudioTurnTest {
    @Test fun aShortInterruptionEndsOnceOnTheNewOperation() {
        val turn = AudioTurn("session", "playback")
        turn.interrupted = true
        assertNull(turn.endCapture())
        assertEquals("recording", turn.adoptCapture("recording")?.operationId)
        assertNull(turn.endCapture())
        assertFailsWith<IllegalStateException> { turn.adoptCapture("another") }
    }

    @Test fun aLongInterruptionEndsAfterAdoption() {
        val turn = AudioTurn("session", "playback")
        turn.interrupted = true
        assertNull(turn.adoptCapture("recording"))
        assertEquals("recording", turn.endCapture()?.operationId)
        assertNull(turn.endCapture())
    }

    @Test fun aNormalRecordingEndsWithoutPlayback() {
        val turn = AudioTurn("session", "recording")
        assertEquals("recording", turn.endCapture()?.operationId)
        assertNull(turn.endCapture())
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
