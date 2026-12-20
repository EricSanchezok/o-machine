// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

package dev.omachine.roamie.bridge

import androidx.test.platform.app.InstrumentationRegistry
import dev.omachine.roamie.audio.*
import java.io.File
import java.nio.ByteBuffer
import java.nio.ByteOrder
import kotlinx.coroutines.*
import kotlinx.coroutines.channels.Channel
import org.junit.Assert.*
import org.junit.Assume.assumeTrue
import org.junit.Test
import uniffi.o_machine_roamie_ffi.*

/**
 * Optional isolated OMS smoke. The test package has its own data directory and never
 * opens the installed app's state. Supply a short-lived invitation through run-as.
 * Only the two fixed Speech previews are used as the virtual microphone input.
 */
class SpeechConversationTest {
    private val context = InstrumentationRegistry.getInstrumentation().targetContext
    private val effects = Channel<VoiceEffect>(Channel.UNLIMITED)
    private val sink = object : AudioSink {
        override fun dispatch(request: AudioRequest) { effects.trySend(request.effect) }
    }

    @Test fun recognizesAndInterruptsCommittedReply() {
        val invitation = File(context.cacheDir, "speech-test-invitation")
        assumeTrue("Requires a disposable paired OMS with Speech", invitation.isFile)
        val uri = try { invitation.readText().trim() } finally { invitation.delete() }
        runBlocking {
            val root = File(context.noBackupFilesDir.canonicalFile, "t-" + localId().take(7)).also { check(it.mkdir()) }
            val state = HostState(ApplicationState.FOREGROUND, NetworkState.ONLINE,
                DeviceCapabilities(VoiceCapabilities(true, false, SpeechAvailability.ONLINE_ONLY,
                    SpeechAvailability.ONLINE_ONLY), false))
            val storage = StorageDirectories(File(root, "data").path, File(root, "media").path,
                File(root, "logs").path)
            RoamieAndroid.initialize(context)
            val worker = NativeSecretVault(AndroidSecretVault(context)).use {
                RoamieRuntimeHandle.open(storage, it, state, defaultRuntimeConfig(), sink)
            }
            try {
                worker.pair(uri, MobilePlatform.ANDROID, "Speech test").use { pairing ->
                    try {
                        worker.activate(pairing).use { session ->
                            withTimeout(90_000) { converse(session) }
                        }
                    } finally { worker.removePairing(pairing) }
                }
            } finally {
                worker.shutdown()
                worker.close()
                root.deleteRecursively()
            }
        }
    }

    private suspend fun converse(session: SessionHandle) {
        while (session.snapshot().environment.data != ConnectionState.CONNECTED) delay(50)
        val speech = session.resolveSpeech(null)
        val english = session.previewVoice(speech, "Ethan", false)
        val chinese = session.previewVoice(speech, "Cherry", true)
        session.voice(VoiceAction.Start(VoiceInteractionMode.HANDS_FREE, VoiceInputFormat.DICTATION))
        val first = effects.receive() as VoiceEffect.StartCapture
        val utterance = detect(english, CaptureMode.HANDS_FREE) {
            session.voice(VoiceAction.SpeechDetected(first.operationId))
        }
        val transcript = recognize(session, speech, first.operationId, utterance)
        assertTrue("English preview not recognized", transcript.contains("hello", ignoreCase = true))
        session.submitTranscript(first.operationId, localId(), transcript)
        val play = effects.receive() as VoiceEffect.PlayReply
        val response = session.prepareReading(speech, play.operationId).use { reading ->
            assertTrue(reading.handsFree())
            reading.synthesizePart(0u)
        }
        assertTrue(response.size > 44)
        val interruption = coroutineScope {
            SpeechOutput {}.use { output ->
                val playback = launch(Dispatchers.IO) { output.play(response); output.drain() }
                delay(100)
                assertTrue("No active playout to interrupt", playback.isActive)
                detect(chinese, CaptureMode.BARGE_IN) {
                    output.stop()
                    playback.join()
                    session.voice(VoiceAction.SpeechDuringPlayback(play.operationId))
                }
            }
        }
        val next = effects.receive() as VoiceEffect.StartCapture
        assertNotEquals(first.operationId, next.operationId)
        try {
            session.voice(VoiceAction.PlaybackFinished(play.operationId))
            fail("A late audio completion stole the next turn")
        } catch (expected: BridgeException.Failed) {
            assertEquals(FailureCode.STALE_OPERATION, expected.failure.code)
        }
        val second = recognize(session, speech, next.operationId, interruption)
        assertTrue("Chinese preview not recognized", second.contains("声音") || second.contains("你好"))
        session.voice(VoiceAction.Interrupt)
        assertEquals(null, session.snapshot().voice.mode)
    }

    private suspend fun recognize(session: SessionHandle, namespace: String,
                                  operation: String, wave: ByteArray): String {
        session.voice(VoiceAction.SpeechEnded(operation))
        val finish = effects.receive() as VoiceEffect.FinishCapture
        assertEquals(operation, finish.operationId)
        return try { session.recognizeCapture(namespace, operation, wave) }
        finally { wave.fill(0) }
    }

    // 24 kHz mono PCM -> 16 kHz, 20 ms frames. Pad with silence to exercise endpointing.
    private suspend fun detect(wave: ByteArray, mode: CaptureMode, start: suspend () -> Unit): ByteArray {
        val pcm = ByteBuffer.wrap(wave).order(ByteOrder.LITTLE_ENDIAN)
        assertEquals(24_000, pcm.getInt(24))
        val detector = PcmTurn(mode, true)
        var started = false
        try {
            repeat((wave.size - 44) / 960 + 45) { frame ->
                val samples = ShortArray(320) { sample ->
                    val offset = 44 + frame * 960 + (sample * 3 / 2) * 2
                    if (offset + 1 < wave.size) pcm.getShort(offset) else 0
                }
                when (detector.accept(samples)) {
                    SpeechSignal.START -> { assertFalse(started); started = true; start() }
                    SpeechSignal.END -> { assertTrue(started); return detector.wave() }
                    SpeechSignal.NONE -> Unit
                    else -> error("Unexpected end of synthetic input")
                }
            }
            error("No utterance end")
        } finally { detector.clear(); wave.fill(0) }
    }
}
