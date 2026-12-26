// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

package dev.omachine.roamie.bridge

import android.media.AudioDeviceInfo
import android.media.AudioManager
import android.os.Build
import androidx.test.core.app.ActivityScenario
import androidx.test.platform.app.InstrumentationRegistry
import dev.omachine.roamie.audio.AudioRouteMode
import dev.omachine.roamie.audio.AudioRoutes
import dev.omachine.roamie.audio.CallOutputLost
import dev.omachine.roamie.audio.SpeechOutput
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.util.concurrent.atomic.AtomicInteger
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import org.junit.Assert.*
import org.junit.Assume.assumeTrue
import org.junit.Test
import uniffi.o_machine_roamie_ffi.CaptureMode
import uniffi.o_machine_roamie_ffi.SpeechCapture
import uniffi.o_machine_roamie_ffi.SpeechSignal

/** Real Rust frames and Android AudioTrack. Inject only the microphone input. */
class CallPlaybackTest {
    private val instrumentation = InstrumentationRegistry.getInstrumentation()
    private val silence = ByteArray(640)
    private val speech by lazy {
        val wav = instrumentation.context.assets.open("nihao.wav").use { it.readBytes() }
        List((wav.size - 44) / 640) { wav.copyOfRange(44 + it * 640, 44 + (it + 1) * 640) }
    }

    private class Turn : AutoCloseable {
        val diagnostics = CallDiagnostics().apply { bindToPairing("isolated") }
        val playback = CallPlayback(diagnostics)
        val writer = kotlinx.coroutines.Job()
        val capture = GuardedCapture(SpeechCapture(CaptureMode.HANDS_FREE))
        val signals = mutableListOf<SpeechSignal>()
        val frames = InputFrames(capture, playback, onSignal = { signals.add(it.signal) }, onObservation = {})
        val firstWrite = CompletableDeferred<Unit>()
        val writes = AtomicInteger()
        @Volatile var route = ""

        init { check(playback.prepare(capture)) }

        fun player(routes: AudioRoutes) = SpeechOutput(routes, { route = it }, playback::started) {
            if (writes.incrementAndGet() == 1) firstWrite.complete(Unit)
        }

        override fun close() {
            writer.cancel()
            playback.detach()?.close()
            capture.close()
        }
    }

    private fun withCall(block: suspend (AudioRoutes) -> Unit) {
        assumeTrue(InstrumentationRegistry.getArguments().getString("isolatedAudio") == "1")
        check(Build.HARDWARE == "ranchu") { "Use an isolated emulator" }
        val context = instrumentation.targetContext
        RoamieAndroid.initialize(context)
        ActivityScenario.launch(ConversationTestActivity::class.java).use {
            val routes = AudioRoutes(context) {}
            try {
                routes.acquire(AudioRouteMode.CALL)
                runBlocking { withTimeout(20_000) { block(routes) } }
            } finally { routes.release() }
        }
    }

    @Test fun tentativeNoiseCanEndBeforeDuringOrAfterPlayerCreation() = withCall { routes ->
        for (resumeAt in listOf("before", "during", "after")) Turn().use { turn ->
            // Freeze delivery of all UI meter observations. Only the input
            // thread's decision is authoritative when a new player arrives.
            speech.take(2).forEach { turn.frames.accept(it, true) }
            assertTrue(turn.diagnostics.summary("isolated").contains("paused"))
            fun resume() { repeat(10) { turn.frames.accept(silence, true) } }
            if (resumeAt == "before") resume()
            val output = turn.player(routes)
            if (resumeAt == "during") resume()
            assertTrue(turn.playback.attach(output, turn.writer))
            if (resumeAt == "after") resume()
            assertTrue(turn.signals.isEmpty())
            assertTrue(turn.diagnostics.summary("isolated").endsWith("resumed"))
            withTimeout(4_000) {
                output.play(wave(200))
                output.drain()
            }
            assertTrue(turn.firstWrite.isCompleted)
            assertEquals("speaker", turn.route)
        }
    }

    @Test fun detachReleasesCaptureAndDoesNotCarryTentativePauseIntoAnotherReply() = withCall {
        Turn().use { turn ->
            speech.take(2).forEach { turn.frames.accept(it, true) }
            assertTrue(turn.diagnostics.summary("isolated").endsWith("paused"))
            turn.playback.detach()
            assertTrue(turn.playback.prepare(turn.capture))
            turn.playback.setPaused(true)
            val paused = turn.diagnostics.summary("isolated")
            turn.playback.setPaused(true)
            assertEquals(paused, turn.diagnostics.summary("isolated"))
            turn.playback.setPaused(false)
        }
    }

    @Test fun confirmedSpeechBeforeAttachmentCannotStartALatePlayer() = withCall { routes ->
        Turn().use { turn ->
            turn.player(routes).use { output ->
                speech.forEach { turn.frames.accept(it, true) }
                assertEquals(listOf(SpeechSignal.START), turn.signals)
                turn.playback.setPaused(false)
                assertFalse(turn.playback.attach(output, turn.writer))
                assertEquals(0, turn.writes.get())
            }
        }
    }

    @Test fun routeChangesAreConfirmedByTheSamePlayingTrack() = withCall { routes ->
        val speakerId: String
        val alternateId: String?
        if (Build.VERSION.SDK_INT >= 31) {
            val manager = checkNotNull(instrumentation.targetContext.getSystemService(AudioManager::class.java))
            val devices = manager.availableCommunicationDevices
            speakerId = devices.first { it.type == AudioDeviceInfo.TYPE_BUILTIN_SPEAKER }.id.toString()
            alternateId = devices.firstOrNull { it.type == AudioDeviceInfo.TYPE_BUILTIN_EARPIECE }?.id?.toString()
        } else {
            speakerId = "speaker"
            alternateId = "auto"
        }
        Turn().use { turn ->
            val player = turn.player(routes)
            assertTrue(turn.playback.attach(player, turn.writer))
            coroutineScope {
                val writer = launch(Dispatchers.IO) { player.play(wave(8_000)) }
                turn.firstWrite.await()
                assertEquals("speaker", turn.route)
                if (alternateId != null) {
                    val expected = if (alternateId == "auto") setOf("speaker", "earpiece") else setOf("earpiece")
                    turn.route = ""
                    routes.select(alternateId)
                    withTimeout(3_000) { while (turn.route !in expected) delay(20) }
                }
                // Speaker-only emulators still have to verify a fresh selection.
                turn.route = ""
                routes.select(speakerId)
                withTimeout(3_000) { while (turn.route != "speaker") delay(20) }
                assertTrue(writer.isActive)
                assertThrows(CallOutputLost::class.java) { routes.select("disconnected") }
                turn.playback.interrupt()
                withTimeout(1_000) { writer.join() }
            }
        }
    }

    @Test fun closingDuringCallRouteVerificationCancelsTheWriter() = withCall { routes ->
        coroutineScope {
            // Exercise call-mode routing, including close before the first write
            // and during a recheck. Media-mode tests cannot enter these paths.
            repeat(8) { index ->
                val output = SpeechOutput(routes) {}
                val started = CompletableDeferred<Unit>()
                val writer = launch(Dispatchers.IO) {
                    started.complete(Unit)
                    output.play(wave(2_000))
                    fail("Closed call reported a successful playback")
                }
                try {
                    started.await()
                    delay(index * 9L)
                    output.setPaused(true)
                    output.setPaused(false)
                } finally {
                    output.close()
                }
                withTimeout(1_000) { writer.join() }
                assertTrue(writer.isCancelled)
            }
        }
    }

    @Test fun keyboardAndEchoDoNotStealPlaybackButSpeechDoes() = withCall { routes ->
        for (echoControlled in listOf(false, true)) Turn().use { turn ->
            val output = turn.player(routes)
            assertTrue(turn.playback.attach(output, turn.writer))
            coroutineScope {
                val writer = launch(Dispatchers.IO) {
                    output.play(wave(5_000))
                    output.drain()
                }
                turn.firstWrite.await()
                val click = silence.copyOf().apply { repeat(6) { this[it * 2 + 1] = 127 } }
                repeat(100) { turn.frames.accept(if (it % 5 == 0) click else silence, echoControlled) }
                assertTrue(turn.signals.isEmpty())
                assertFalse(turn.diagnostics.summary("isolated").contains("paused"))
                // The VAD analysis window can straddle the noise and speech.
                // Stop at the first tentative pause, before a full word confirms it.
                for (frame in speech.take(8)) {
                    turn.frames.accept(frame, echoControlled)
                    if (turn.diagnostics.summary("isolated").endsWith("paused")) break
                }
                val history = turn.diagnostics.summary("isolated")
                assertTrue("echoControlled=$echoControlled $history", history.endsWith("paused"))
                delay(60)
                val pausedWrites = turn.writes.get()
                repeat(70) { turn.frames.accept(silence, echoControlled) }
                assertTrue(turn.signals.isEmpty())
                withTimeout(2_000) { while (turn.writes.get() == pausedWrites) delay(10) }
                assertTrue(writer.isActive)
                speech.forEach { turn.frames.accept(it, echoControlled) }
                repeat(130) { turn.frames.accept(silence, echoControlled) }
                assertEquals(listOf(SpeechSignal.START, SpeechSignal.END), turn.signals)
                withTimeout(1_000) { writer.join() }
                assertTrue(turn.writer.isCancelled)
                val stoppedWrites = turn.writes.get()
                turn.playback.setPaused(false)
                val late = runCatching { output.play(wave(200)) }.exceptionOrNull()
                assertTrue(late is kotlinx.coroutines.CancellationException)
                assertEquals(stoppedWrites, turn.writes.get())
            }
        }
    }

    private fun wave(durationMs: Int): ByteArray {
        val bytes = ByteArray(44 + 48 * durationMs)
        ByteBuffer.wrap(bytes).order(ByteOrder.LITTLE_ENDIAN)
            .putInt(24, 24_000).putInt(40, bytes.size - 44)
        return bytes
    }
}
