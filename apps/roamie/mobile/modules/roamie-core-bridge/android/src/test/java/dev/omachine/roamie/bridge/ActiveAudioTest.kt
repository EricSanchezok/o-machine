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
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlin.test.assertTrue
import kotlinx.coroutines.Job

class ActiveAudioTest {
    @Test fun onlyTheOwningPairingCanShareBoundedAnonymousCallEvents() {
        val diagnostics = CallDiagnostics()
        diagnostics.record(CallDiagnostics.Event.START)
        assertEquals("", diagnostics.summary("private-pairing"))
        diagnostics.bindToPairing("private-pairing")
        assertFailsWith<IllegalStateException> { diagnostics.bindToPairing("different") }
        repeat(50) {
            diagnostics.record(CallDiagnostics.Event.PAUSED)
            diagnostics.record(CallDiagnostics.Event.RESUMED)
        }
        diagnostics.record(CallDiagnostics.Event.OUTPUT, "private-port")
        repeat(2) { diagnostics.record(CallDiagnostics.Event.OUTPUT, "speaker") }
        assertEquals("", diagnostics.summary("different"))
        val report = diagnostics.summary("private-pairing").trim().lines()
        assertEquals(65, report.size)
        assertTrue(report.drop(1).all { it.matches(Regex("[0-9]+ (paused|resumed|output (unknown|speaker))")) })
        assertTrue(report[63].endsWith("output unknown"))
        assertTrue(report.last().endsWith("output speaker"))
    }

    @Test fun stoppingPlaybackRetainsCallAndSeparateRecognitionSlot() {
        val call = ActiveAudio.HandsFreeCall("session", "microphone", CallDiagnostics())
        val recognitionJob = Job()
        val playbackJob = Job()
        call.recognitionOperation = "rec-1"
        call.recognitionJob = recognitionJob
        call.playbackOperation = "reply-1"
        call.playbackJob = playbackJob
        call.playing = true

        call.cancelPlayback()

        assertFalse(call.playing)
        assertFalse(call.silenced)
        assertNull(call.playbackOperation)
        assertNull(call.playbackJob)
        assertTrue(playbackJob.isCancelled)
        assertEquals("microphone", call.captureOperation)
        assertEquals("rec-1", call.recognitionOperation)
        assertFalse(recognitionJob.isCancelled)
        recognitionJob.cancel()
    }

    @Test fun stopCaptureDetachesActivePlaybackIntoManualPlayback() {
        val call = ActiveAudio.HandsFreeCall("session", "microphone", CallDiagnostics())
        val recognitionJob = Job()
        val playbackJob = Job()
        call.recognitionOperation = "rec-1"
        call.recognitionJob = recognitionJob
        call.playbackOperation = "reply-1"
        call.playbackJob = playbackJob
        call.playing = true

        val detached = call.detachToManualPlayback()
        assertNotNull(detached)
        assertEquals("reply-1", detached.operation)
        assertTrue(detached.playing)
        assertFalse(playbackJob.isCancelled)
        assertTrue(recognitionJob.isCancelled)
        assertNull(call.playbackOperation)
        playbackJob.cancel()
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
                Thread.yield()
            }
        }
        assertTrue(firstFrame.await(3, TimeUnit.SECONDS))
        guarded.close()
        reader.join(3_000)
        assertFalse(reader.isAlive)
        assertTrue(closed.get())
        assertFalse(useAfterClose.get())
        assertNull(guarded.useIfOpen { it.accept() })
        val error = assertFailsWith<HostFailure> { guarded.finishAndClose { it.accept() } }
        assertEquals(HostFailureCode.AUDIO_FAILURE.wire, error.code)
    }
}
