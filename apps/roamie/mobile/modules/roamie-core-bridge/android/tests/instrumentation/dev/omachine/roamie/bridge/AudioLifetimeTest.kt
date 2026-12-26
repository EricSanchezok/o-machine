// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

package dev.omachine.roamie.bridge

import android.app.Application
import android.os.Build
import android.os.Looper
import androidx.test.core.app.ActivityScenario
import androidx.test.platform.app.InstrumentationRegistry
import dev.omachine.roamie.audio.AudioRouteMode
import dev.omachine.roamie.audio.AudioRoutes
import dev.omachine.roamie.audio.Microphone
import dev.omachine.roamie.audio.SpeechOutput
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeout
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Assume.assumeTrue
import org.junit.Test
import uniffi.o_machine_roamie_ffi.ApplicationState

/** Exercise real Android audio handles. Use the microphone test only on a muted emulator. */
class AudioLifetimeTest {
    @Test fun interruptedPlaybackCanCloseDuringWriteAndDrain() = runBlocking {
        withTimeout(15_000) {
            repeat(12) {
                val playing = CountDownLatch(1)
                val wave = silentWave()
                SpeechOutput { playing.countDown() }.use { output ->
                    val writer = launch(Dispatchers.IO) { output.play(wave) }
                    assertTrue(playing.await(3, TimeUnit.SECONDS))
                    val drain = launch(Dispatchers.IO) { output.drain() }
                    output.stop()
                    output.close()
                    writer.join()
                    drain.join()
                    assertTrue(wave.all { it == 0.toByte() })
                    val late = silentWave()
                    val interrupted = runCatching { output.play(late) }.exceptionOrNull()
                    assertTrue(interrupted is kotlinx.coroutines.CancellationException)
                    assertTrue(late.all { it == 0.toByte() })
                }
            }
        }
    }

    @Test fun tentativeSpeechDoesNotConsumeOrDiscardQueuedPlayback() = runBlocking {
        withTimeout(10_000) {
            val playing = CountDownLatch(1)
            val resumed = CountDownLatch(1)
            SpeechOutput {
                if (playing.count != 0L) playing.countDown() else resumed.countDown()
            }.use { output ->
                output.setPaused(true)
                val writer = launch(Dispatchers.IO) { output.play(silentWave()); output.drain() }
                delay(250)
                assertTrue(playing.count == 1L && writer.isActive)
                output.setPaused(false)
                assertTrue(playing.await(2, TimeUnit.SECONDS))
                output.setPaused(true)
                delay(250)
                assertTrue(writer.isActive)
                output.setPaused(false)
                writer.join()
                assertTrue(resumed.count == 0L)
            }
        }
    }

    @Test fun lateMuteCannotReopenASuspendedCallOrDiscardItsLastReport() = runBlocking {
        val app = InstrumentationRegistry.getInstrumentation().targetContext.applicationContext as Application
        lateinit var host: RuntimeHost
        val states = java.util.concurrent.CopyOnWriteArrayList<Map<String, Any>>()
        val voice = VoiceCoordinator(app, { host }) { states.add(it) }
        host = RuntimeHost(app, voice) {}
        host.transition(ApplicationState.FOREGROUND)
        try {
            val denied = runCatching {
                voice.command("test", "hands_free", "") { error("permission denied") }
            }
            assertTrue(denied.isFailure)
            assertNull(voice.diagnostics)
            voice.suspendAudio()
            voice.command("test", "mute", "") { error("unexpected permission request") }
            assertNull(states.last()["callGeneration"])
            assertEquals(false, states.last()["muted"])
            val unmute = runCatching {
                voice.command("test", "unmute", "") { error("must not reach permission") }
            }.exceptionOrNull()
            assertEquals("operation_cancelled", (unmute as? HostFailure)?.code)
        } finally {
            voice.shutdown()
            host.shutdown().join()
        }
    }

    @Test fun cancellingDuringPermissionNeverReachesTheRuntime() = runBlocking {
        val app = InstrumentationRegistry.getInstrumentation().targetContext.applicationContext as Application
        lateinit var host: RuntimeHost
        val voice = VoiceCoordinator(app, { host }) {}
        host = RuntimeHost(app, voice) {}
        host.transition(ApplicationState.FOREGROUND)
        var requested = false
        try {
            val error = runCatching {
                voice.command("test", "hands_free", "") {
                    requested = true
                    voice.suspendAudio()
                }
            }.exceptionOrNull()
            assertTrue(requested)
            assertEquals("operation_cancelled", (error as? HostFailure)?.code)
        } finally {
            voice.shutdown()
            host.shutdown().join()
        }
    }

    @Test fun deviceQueriesLeaveTheUiAndAudioCommandThreadsFree() {
        requireIsolatedAudio()
        ActivityScenario.launch(ConversationTestActivity::class.java).use {
            val context = InstrumentationRegistry.getInstrumentation().targetContext
            val routes = AudioRoutes(context) {}
            runBlocking {
                val reported = CompletableDeferred<Boolean>()
                val releaseReporter = CountDownLatch(1)
                val observer = launch(Dispatchers.Main) {
                    routes.observe { _, options ->
                        reported.complete(Looper.myLooper() != Looper.getMainLooper() &&
                            options.any { it.name == "speaker" })
                        releaseReporter.await(5, TimeUnit.SECONDS)
                    }
                }
                try {
                    routes.acquire(AudioRouteMode.CALL)
                    withTimeout(5_000) {
                        assertTrue(reported.await())
                        withContext(Dispatchers.Main) { assertTrue(Looper.myLooper() == Looper.getMainLooper()) }
                        routes.release()
                        assertEquals(1L, releaseReporter.count)
                    }
                } finally {
                    releaseReporter.countDown()
                    routes.release()
                    observer.cancelAndJoin()
                }
            }
        }
    }

    @Test fun aCancelledStartReleasesPreparedHardwareWithoutReading() = runBlocking {
        requireIsolatedAudio()
        val cancelled = Microphone.start(
            canStart = { false },
            onFrame = { _, _ -> error("Unexpected frame") },
            onFailure = { error("Unexpected recording") },
        )
        assertNull(cancelled)
    }

    private fun requireIsolatedAudio() {
        assumeTrue(InstrumentationRegistry.getArguments().getString("isolatedAudio") == "1")
        check(Build.HARDWARE == "ranchu") { "Use a muted Android emulator" }
    }

    @Test fun stalledFrameDoesNotSkipTeardownOrBlockTheNextRecording() = runBlocking {
        requireIsolatedAudio()
        val frame = CountDownLatch(1)
        val resume = CountDownLatch(1)
        val returned = CountDownLatch(1)
        val microphone = checkNotNull(Microphone.start({ true }, { _, _ ->
            frame.countDown()
            resume.await(5, TimeUnit.SECONDS)
            returned.countDown()
            false
        }, {}))
        try {
            assertTrue(frame.await(3, TimeUnit.SECONDS))
            microphone.close()
            assertTrue(returned.count == 1L)
        } finally {
            resume.countDown()
            microphone.close()
        }
        assertTrue(returned.await(3, TimeUnit.SECONDS))
        val next = CountDownLatch(1)
        checkNotNull(Microphone.start({ true }, { _, _ -> next.countDown(); false }, {})).use {
            assertTrue(next.await(3, TimeUnit.SECONDS))
        }
    }

    private fun silentWave(): ByteArray {
        val bytes = ByteArray(44 + 24_000 * 2 * 2)
        ByteBuffer.wrap(bytes).order(ByteOrder.LITTLE_ENDIAN)
            .putInt(24, 24_000)
            .putInt(40, bytes.size - 44)
        return bytes
    }
}
