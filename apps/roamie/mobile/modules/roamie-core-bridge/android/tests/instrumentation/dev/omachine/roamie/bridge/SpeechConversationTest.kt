// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

package dev.omachine.roamie.bridge

import android.app.Instrumentation
import android.os.Bundle
import android.os.SystemClock.elapsedRealtimeNanos
import androidx.test.platform.app.InstrumentationRegistry
import dev.omachine.roamie.audio.*
import java.io.File
import java.nio.ByteBuffer
import java.nio.ByteOrder
import kotlinx.coroutines.*
import kotlinx.coroutines.channels.Channel
import org.json.JSONObject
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

    @Test fun previewsCurrentVoice() = withSpeechSession { session, target, voice ->
        val wave = session.previewVoice(target.namespace, voice, false, target.revision, null)
        assertTrue(wave.size > 44)
        assertEquals(24_000, ByteBuffer.wrap(wave).order(ByteOrder.LITTLE_ENDIAN).getInt(24))
        assertEquals(target.revision, session.resolveSpeech(target.namespace).revision)
        report("preview_samples", (wave.size - 44) / 2L)
    }

    private fun withSpeechSession(checkSpeech: suspend (SessionHandle, ResolvedSpeech, String) -> Unit) {
        val invitation = File(context.cacheDir, "speech-test-invitation")
        val required = InstrumentationRegistry.getArguments().getString("requireSpeech") == "1"
        if (required) assertTrue("Missing test invitation", invitation.isFile)
        else assumeTrue("Requires a disposable paired OMS with Speech", invitation.isFile)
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
                            withTimeout(90_000) {
                                while (session.snapshot().environment.data != ConnectionState.CONNECTED) delay(50)
                                val target = session.resolveSpeech(null)
                                val directory = session.screenAction("""{"action":"speech_directory"}""")
                                val selected = JSONObject(directory).getJSONObject("selected")
                                assertEquals(target.namespace, selected.getString("namespace"))
                                assertEquals(target.revision, selected.getString("revision"))
                                checkSpeech(session, target, selected.getString("voice"))
                            }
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

    @Test fun recognizesAndInterruptsCommittedReply() = withSpeechSession { session, target, voice ->
        val speech = target.namespace
        val english = session.previewVoice(speech, voice, false, target.revision, null)
        val chinese = session.previewVoice(speech, voice, true, target.revision, null)
        session.voice(VoiceAction.Start(VoiceInteractionMode.HANDS_FREE, VoiceInputFormat.DICTATION))
        val first = effects.receive() as VoiceEffect.StartCapture
        session.openCapture(first.operationId, CaptureMode.HANDS_FREE).use { microphone ->
            checkConversation(session, speech, first.operationId, microphone, english, chinese)
        }
    }

    @Test fun recognizesOneLongTurn() = withSpeechSession { session, target, voice ->
        val namespace = target.namespace
        val english = previewFrames(session.previewVoice(namespace, voice, false, target.revision, null))
        val chinese = previewFrames(session.previewVoice(namespace, voice, true, target.revision, null))
        // Use the same two public previews as the short probe. Keep their natural
        // internal pauses but not long leading/trailing padding between copies.
        val speech = buildList {
            while (size < 3_100) {
                addAll(english)
                addAll(chinese)
            }
        }
        session.voice(VoiceAction.Start(VoiceInteractionMode.HANDS_FREE, VoiceInputFormat.DICTATION))
        val operation = (effects.receive() as VoiceEffect.StartCapture).operationId
        session.openCapture(operation, CaptureMode.HANDS_FREE).use { input ->
            detect(input, speech, "HANDS_FREE") {
                session.voice(VoiceAction.SpeechDetected(operation))
            }
            assertTrue("No partial recognition or message", effects.tryReceive().isFailure)
            val before = elapsedRealtimeNanos()
            val text = recognize(session, namespace, operation)
            report("long_recognition_ms", (elapsedRealtimeNanos() - before) / 1_000_000)
            report("long_input_ms", speech.size * 20L)
            assertTrue("Missing English preview", "hello" in text.lowercase() || "today" in text.lowercase())
            assertTrue("Missing Chinese preview", "你好" in text || "声音" in text)
            session.voice(VoiceAction.Interrupt)
        }
    }

    private suspend fun checkConversation(session: SessionHandle, speech: String, operation: String,
                                          microphone: SpeechCapture, english: ByteArray, chinese: ByteArray) {
        detect(microphone, previewFrames(english), "HANDS_FREE") {
            session.voice(VoiceAction.SpeechDetected(operation))
        }
        val endOfSpeech = elapsedRealtimeNanos()
        val transcript = recognize(session, speech, operation)
        val recognized = elapsedRealtimeNanos()
        report("recognition_ms", (recognized - endOfSpeech) / 1_000_000)
        // A greeting may be omitted or punctuated differently. Require a phrase
        // from this preview, including words beyond the initial "Hello".
        val englishWords = transcript.lowercase().split(Regex("[^a-z]+")).toSet()
        val englishMatches = setOf("hello", "how", "sound", "what", "like", "today").count { it in englishWords }
        report("english_greeting", if ("hello" in englishWords) 1L else 0L)
        report("english_keywords", englishMatches.toLong())
        assertTrue("English preview not recognized", englishMatches >= 2)
        val play = effects.receive() as VoiceEffect.PlayReply
        val committed = elapsedRealtimeNanos()
        report("transcript_to_reply_ms", (committed - recognized) / 1_000_000)
        assertTrue(microphone.preparePlayback())
        session.prepareReading(speech, play.operationId).use { reading ->
            assertTrue(reading.handsFree())
            coroutineScope {
                val firstOutput = CompletableDeferred<Long>()
                val routes = AudioRoutes(context) {}
                routes.acquire(AudioRouteMode.CALL)
                try {
                    SpeechOutput(routes) { firstOutput.complete(elapsedRealtimeNanos()) }.use { output ->
                        val playback = launch(Dispatchers.IO) { playReading(reading, output) }
                        val outputAt = firstOutput.await()
                        microphone.playbackStarted()
                        report("reply_to_output_meter_ms", (outputAt - committed) / 1_000_000)
                        report("end_to_output_meter_ms", (outputAt - endOfSpeech) / 1_000_000)
                        assertTrue("No active playout to interrupt", playback.isActive)
                        detect(microphone, previewFrames(chinese), "BARGE_IN") {
                            val onset = elapsedRealtimeNanos()
                            output.stop()
                            report("onset_to_stop_us", (elapsedRealtimeNanos() - onset) / 1_000)
                            playback.cancelAndJoin()
                            microphone.playbackFinished()
                            session.voice(VoiceAction.SpeechDetected(operation))
                        }
                    }
                } finally { routes.release() }
            }
        }
        val current = session.voiceSnapshot().capture as VoiceCaptureState.Listening
        assertEquals(operation, current.operationId)
        try {
            session.voice(VoiceAction.PlaybackFinished(play.operationId))
            fail("A late audio completion stole the next turn")
        } catch (expected: BridgeException.Failed) {
            assertEquals(FailureCode.STALE_OPERATION, expected.failure.code)
        }
        val second = recognize(session, speech, operation)
        val chineseMatches = listOf("你好", "我的", "声音", "今天", "一起", "什么").count { it in second }
        report("mandarin_greeting", if (second.contains("你好")) 1L else 0L)
        report("mandarin_keywords", chineseMatches.toLong())
        assertTrue("Chinese preview not recognized", chineseMatches >= 2)
        session.voice(VoiceAction.Interrupt)
        assertEquals(null, session.snapshot().voice.mode)
    }

    private suspend fun recognize(session: SessionHandle, namespace: String, operation: String): String {
        session.voice(VoiceAction.SpeechEnded(operation))
        val finish = effects.receive() as VoiceEffect.TranscribeUtterance
        assertEquals(operation, finish.captureId)
        assertNotEquals(operation, finish.operationId)
        val message = localId()
        assertEquals(
            UtteranceOutcome.ENQUEUED,
            session.transcribeUtterance(namespace, finish.operationId, message),
        )
        val chat = session.snapshot().chat
        return chat.outbox.singleOrNull { it.localMessageId == message }?.content?.text
            ?: chat.messages.single { it.localMessageId == message }.parts.filterIsInstance<ChatPart.Text>()
                .joinToString("") { it.text }
    }

    // 24 kHz mono PCM -> 16 kHz, 20 ms frames.
    private fun previewFrames(wave: ByteArray): List<ByteArray> {
        val pcm = ByteBuffer.wrap(wave).order(ByteOrder.LITTLE_ENDIAN)
        assertEquals(24_000, pcm.getInt(24))
        val frames = List((wave.size - 44 + 959) / 960) { frame ->
            val samples = ByteBuffer.allocate(640).order(ByteOrder.LITTLE_ENDIAN)
            repeat(320) { sample ->
                val offset = 44 + frame * 960 + (sample * 3 / 2) * 2
                samples.putShort(if (offset + 1 < wave.size) pcm.getShort(offset) else 0)
            }
            samples.array()
        }
        wave.fill(0)
        val first = frames.indexOfFirst(::isActiveFrame)
        val last = frames.indexOfLast(::isActiveFrame)
        check(first >= 0)
        return frames.subList((first - 5).coerceAtLeast(0), (last + 6).coerceAtMost(frames.size))
    }

    private fun isActiveFrame(frame: ByteArray): Boolean {
        val samples = ByteBuffer.wrap(frame).order(ByteOrder.LITTLE_ENDIAN)
        return frame.indices.step(2).any { kotlin.math.abs(samples.getShort(it).toInt()) > 480 }
    }

    private suspend fun detect(detector: SpeechCapture, speech: List<ByteArray>, metric: String, start: suspend () -> Unit) {
        val durations = mutableListOf<Long>()
        val silence = ByteArray(640)
        var started = false
        var firstActive: Int? = null
        var lastActive = 0
        try {
            repeat(speech.size + 150) { frame ->
                val samples = speech.getOrElse(frame) { silence }
                val before = elapsedRealtimeNanos()
                val signal = detector.acceptFrame(samples, true).signal
                durations += (elapsedRealtimeNanos() - before) / 1_000
                // Process synthetic input without sleeping. Derive detector latency
                // from the input sample clock, separate from API and device timings.
                if (isActiveFrame(samples)) {
                    if (firstActive == null) firstActive = frame
                    lastActive = frame
                }
                when (signal) {
                    SpeechSignal.START -> {
                        assertFalse(started)
                        started = true
                        start()
                        report("${metric}_attack_ms", (frame - checkNotNull(firstActive) + 1) * 20L)
                    }
                    SpeechSignal.END -> {
                        assertTrue(started)
                        assertTrue("Cut off before the last preview", frame >= speech.size)
                        report("${metric}_tail_ms", (frame - lastActive) * 20L)
                        return
                    }
                    SpeechSignal.NONE -> Unit
                    else -> error("Unexpected end of synthetic input")
                }
            }
            error("No utterance end")
        } finally {
            speech.forEach { it.fill(0) }
            if (durations.isNotEmpty()) {
                durations.sort()
                report("${metric}_frames", durations.size.toLong())
                report("${metric}_p50_us", durations[durations.size / 2])
                report("${metric}_p95_us", durations[durations.size * 95 / 100])
                report("${metric}_max_us", durations.last())
            }
        }
    }

    // Diagnostic timings only. Emulator load varies and provider latency is external.
    private fun report(metric: String, value: Long) {
        InstrumentationRegistry.getInstrumentation().sendStatus(2, Bundle().apply {
            putString(Instrumentation.REPORT_KEY_STREAMRESULT, "speech $metric=$value\n")
        })
    }
}
