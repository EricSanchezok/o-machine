// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

package dev.omachine.roamie.bridge

import android.app.Application
import dev.omachine.roamie.audio.AudioRoute
import dev.omachine.roamie.audio.AudioRouteMode
import dev.omachine.roamie.audio.AudioRoutes
import dev.omachine.roamie.audio.CallOutputLost
import dev.omachine.roamie.audio.Microphone
import dev.omachine.roamie.audio.SpeechOutput
import java.util.concurrent.atomic.AtomicLong
import kotlinx.coroutines.*
import kotlinx.coroutines.channels.Channel
import uniffi.o_machine_roamie_ffi.*

/** The Rust sink must return before the worker handles another command. Only this queue
 * changes the active turn. Network and audio work never block the queue. */
internal class VoiceCoordinator(
    context: Application,
    private val host: () -> RuntimeHost,
    private val notify: (Map<String, Any>) -> Unit,
) : AudioSink {
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    private val queue = Channel<suspend () -> Unit>(Channel.UNLIMITED)
    private val epoch = AtomicLong()
    private val preferences = context.getSharedPreferences("roamie.speech", 0)
    private val routes = AudioRoutes(context) { suspendAudio("audio_interrupted") }
    private var speechNamespace: String? = null
    @Volatile private var generation: String? = null
    val recordingIntent = RecordingIntent()
    @Volatile private var activeRecordingId: String? = null
    @Volatile private var notice: String? = null
    @Volatile private var route = "auto"
    @Volatile private var availableRoutes: List<Map<String, String>> = emptyList()
    @Volatile private var muted = false
    @Volatile private var active: AudioTurn? = null
    @Volatile private var level = 0.0
    private val consumer: Job

    init {
        scope.launch { routes.observe(::updateRoutes) }
        consumer = scope.launch {
            for (work in queue) {
                try { work() }
                catch (error: Exception) {
                    if (isActive && active?.silenced != true) fail(active, failureCode(error))
                }
            }
        }
    }

    override fun dispatch(request: AudioRequest) {
        if (!queue.trySend { applyEffect(request) }.isSuccess) {
            throw BridgeException.Failed(Failure(FailureCode.CLOSED, RecoveryAction.STOP, null))
        }
    }

    private suspend fun serialized(work: suspend () -> Unit) {
        val result = CompletableDeferred<Unit>()
        if (!queue.trySend {
                try { work(); result.complete(Unit) }
                catch (error: Exception) { result.completeExceptionally(error) }
            }.isSuccess) throw HostFailure("closed")
        result.await()
    }

    suspend fun command(
        id: String,
        command: String,
        argument: String,
        requireMicrophone: suspend () -> Unit,
    ) {
        if (command == "cancel" || command == "stop" || command == "mute") {
            epoch.incrementAndGet()
            if (generation == id) active?.silence()
            serialized { interrupt(id, command == "mute") }
            return
        }
        if (command == "stop_preview") {
            serialized {
                if (generation == id && active?.previewOwner == argument) stopLocal()
            }
            return
        }
        if (command == "route") {
            serialized {
                if (generation == id) updateRoutes(argument, routes.select(argument))
                else throw HostFailure("stale_session")
            }
            return
        }
        if (command == "finish_recording" || command == "cancel_recording") {
            serialized {
                if (generation != id || activeRecordingId != argument) throw HostFailure("operation_cancelled")
                activeRecordingId = null
                if (command == "cancel_recording") {
                    interrupt(id, false)
                } else {
                    host().withSession(id) { session ->
                        val turn = active
                        val operation = turn?.operation
                        if (operation == null || turn.capture == null) {
                            // The finger lifted before the microphone opened.
                            session.voice(VoiceAction.Interrupt)
                            throw HostFailure("audio_empty")
                        }
                        session.voice(VoiceAction.Finish(operation))
                    }
                }
            }
            return
        }
        val start = when (command) {
            "hands_free", "unmute" -> VoiceAction.Start(VoiceInteractionMode.HANDS_FREE, VoiceInputFormat.DICTATION)
            "dictation" -> VoiceAction.Start(VoiceInteractionMode.PUSH_TO_TALK, VoiceInputFormat.DICTATION)
            "audio_message" -> VoiceAction.Start(VoiceInteractionMode.PUSH_TO_TALK, VoiceInputFormat.AUDIO_MESSAGE)
            "read" -> VoiceAction.Play(argument)
            else -> throw HostFailure("unavailable")
        }
        val recordingId = argument.takeIf { command == "dictation" || command == "audio_message" }
        if (recordingId != null && !recordingIntent.isRequested(recordingId)) throw HostFailure("operation_cancelled")
        // Capture the attempt before waiting for permission or the remote service.
        // Hangup must invalidate both waits, including an unmute after a long pause.
        val expected = epoch.incrementAndGet()
        if (start is VoiceAction.Start) {
            requireMicrophone()
            checkStart(expected, recordingId)
        }
        host().withSession(id) { session ->
            val speech = if (command == "audio_message") null else session.resolveSpeech(preferredSpeech(session))
            serialized {
                checkStart(expected, recordingId)
                if (active?.preview == true) stopLocal()
                host().speechTarget = speech
                host().refreshPermissions()
                checkStart(expected, recordingId)
                session.voice(start)
                if (epoch.get() != expected || !host().isForeground() ||
                    (recordingId != null && !recordingIntent.isRequested(recordingId))) {
                    runCatching { session.voice(VoiceAction.Interrupt) }
                    throw HostFailure("operation_cancelled")
                }
                if (command == "hands_free") resetRoutes()
                activeRecordingId = recordingId
                generation = id
                speechNamespace = speech?.namespace
                notice = null
                muted = false
                sendState()
            }
        }
    }

    private fun checkStart(expected: Long, recordingId: String?) {
        if (recordingId != null && !recordingIntent.isRequested(recordingId)) throw HostFailure("operation_cancelled")
        if (epoch.get() != expected || !host().isForeground()) throw HostFailure("operation_cancelled")
    }

    fun preferredSpeech(session: SessionHandle): String? = preferences.getString(selectionKey(session), null)

    suspend fun selectSpeech(session: SessionHandle, namespace: String?) = serialized {
        if (active != null) throw HostFailure("audio_failure")
        preferences.edit().putString(selectionKey(session), namespace).apply()
    }

    private fun selectionKey(session: SessionHandle): String {
        val channel = session.id().channel
        return channel.machineId + "/" + channel.sourceId
    }

    suspend fun preview(
        id: String, owner: String, namespace: String, voice: String, chinese: Boolean,
        revision: String, synthesisSpeed: Double?,
    ) = serialized {
        if (!host().isForeground() || active?.preview == false) throw HostFailure("audio_failure")
        host().withSession(id) { session ->
            if (session.voiceSnapshot().mode != null) throw HostFailure("audio_failure")
        }
        if (!host().isForeground()) throw HostFailure("operation_cancelled")
        stopLocal()
        activeRecordingId = null
        generation = id
        val turn = AudioTurn(id, null, previewOwner = owner)
        active = turn
        // Stop must be available while the provider is still synthesizing.
        sendState()
        launchTurnWork(turn) { session ->
            val wave = session.previewVoice(namespace, voice, chinese, revision, synthesisSpeed)
            serialized { prepareOutput(turn) }
            val output = checkNotNull(turn.output)
            output.play(wave)
            output.drain()
            queue.trySend { if (turn === active) stopLocal() }
        }
    }

    private suspend fun applyEffect(request: AudioRequest) {
        val id = request.sessionId.generation
        if (generation != id) return
        if (request.effect == VoiceEffect.StopAudio) {
            if (active?.preview != true) stopLocal()
            val recordingId = activeRecordingId ?: return
            // A queued stop may precede the start of a newer recording. Release
            // the old hardware first, then check which capture the worker owns.
            val capture = host().withSession(id) { it.voiceSnapshot().capture }
            if (capture !is VoiceCaptureState.Listening) {
                activeRecordingId = null
                if (recordingIntent.clear(recordingId) != null) sendState("audio_interrupted", recordingId)
            }
            return
        }
        if (!host().isForeground() || muted) {
            interrupt(id, muted)
            return
        }
        when (val effect = request.effect) {
            is VoiceEffect.StartCapture -> {
                val attempt = epoch.get()
                val voice = host().withSession(id) { it.voiceSnapshot() }
                val listening = voice.capture as? VoiceCaptureState.Listening ?: return
                if (listening.operationId != effect.operationId || epoch.get() != attempt || !host().isForeground()) return
                val handsFree = voice.mode == VoiceInteractionMode.HANDS_FREE
                if (!handsFree && activeRecordingId?.let(recordingIntent::isRequested) != true) return
                stopLocal()
                val turn = AudioTurn(
                    id, effect.operationId, handsFree = handsFree,
                    recordingId = if (handsFree) null else activeRecordingId,
                )
                active = turn
                if (handsFree) sendState()
                startMicrophone(turn, if (handsFree) CaptureMode.HANDS_FREE else CaptureMode.HOLD)
            }
            is VoiceEffect.TranscribeUtterance -> {
                val turn = active?.takeIf { it.operation == effect.captureId && !it.silenced } ?: return
                val input = turn.capture?.useIfOpen { it } ?: return
                val namespace = checkNotNull(speechNamespace)
                launchTurnWork(turn) { session ->
                    if (!session.transcribeUtterance(namespace, effect.operationId, localId(), input)) {
                        queue.trySend {
                            if (turn === active && !turn.silenced) {
                                notice = "recognition"
                                sendState()
                            }
                        }
                    }
                }
            }
            is VoiceEffect.FinishCapture -> {
                val turn = active?.takeIf { it.operation == effect.operationId && !it.silenced } ?: return
                val microphone = checkNotNull(turn.microphone)
                turn.microphone = null
                if (!microphone.stopAndAwait()) {
                    fail(turn, "audio_failure")
                    return
                }
                val capture = checkNotNull(turn.capture)
                turn.capture = null
                turn.observation = null
                val data = try {
                    capture.finishAndClose { it.finishWave() }
                } catch (error: BridgeException.Failed) {
                    if (error.failure.code != FailureCode.INVALID_ATTACHMENT) throw error
                    fail(turn, "audio_empty")
                    return
                }
                routes.release()
                level = 0.0
                sendState()
                val namespace = speechNamespace
                launchTurnWork(turn) { session ->
                    try {
                        if (effect.inputFormat == VoiceInputFormat.AUDIO_MESSAGE) {
                            val recording = StagedAttachment(localId(), localId(), "audio/wav", "voice.wav", data)
                            session.submitRecording(effect.operationId, recording)
                        } else {
                            val text = session.recognizeCapture(checkNotNull(namespace), effect.operationId, data)
                            currentCoroutineContext().ensureActive()
                            session.submitTranscript(effect.operationId, localId(), text)
                        }
                    } finally { data.fill(0) }
                    queue.trySend { if (turn === active) stopLocal() }
                }
            }
            is VoiceEffect.PlayReply -> {
                val voice = host().withSession(id) { it.voiceSnapshot() }
                val playback = voice.playback as? SpeechPlaybackState.Playing ?: return
                if (playback.operationId != effect.operationId || !host().isForeground()) return
                val turn = if (voice.mode == VoiceInteractionMode.HANDS_FREE) {
                    val call = active?.takeIf { it.handsFree && !it.silenced } ?: return
                    if (call.capture?.useIfOpen { it.preparePlayback() } != true) return
                    call
                } else {
                    stopLocal()
                    AudioTurn(id, effect.operationId).also { active = it }
                }
                val operation = effect.operationId
                turn.playback = operation
                val namespace = checkNotNull(speechNamespace)
                if (turn.handsFree) prepareOutput(turn)
                launchTurnWork(turn) { session ->
                    session.prepareReading(namespace, operation).use { reading ->
                        if (!turn.handsFree) serialized { prepareOutput(turn) }
                        playReading(reading, checkNotNull(turn.output))
                    }
                    queue.trySend {
                        if (turn !== active || turn.silenced || turn.playback != operation) return@trySend
                        if (turn.handsFree) turn.stopPlayback() else stopLocal()
                        sessionAction(turn, VoiceAction.PlaybackFinished(operation))
                        sendState()
                    }
                }
            }
            VoiceEffect.StopAudio -> Unit
        }
    }

    private fun prepareOutput(turn: AudioTurn) {
        if (active !== turn || !host().isForeground()) throw CancellationException()
        if (!turn.handsFree) routes.acquire(AudioRouteMode.MEDIA_PLAYBACK)
        if (turn.silenced || !host().isForeground()) throw CancellationException()
        val operation = turn.playback
        turn.output = SpeechOutput(forCall = turn.handsFree) { value ->
            if (turn === active && !turn.silenced && turn.playback == operation) {
                if (!turn.playing) turn.capture?.useIfOpen { it.playbackStarted() }
                turn.playing = true
                updateLevel(value)
            }
        }
        turn.output?.setPaused(turn.observation?.pausePlayback == true)
        sendState()
    }

    private fun startMicrophone(turn: AudioTurn, mode: CaptureMode) {
        routes.acquire(if (turn.handsFree) AudioRouteMode.CALL else AudioRouteMode.HOLD_CAPTURE)
        // An interruption may have arrived while Android was moving the route.
        if (turn.silenced || !host().isForeground()) {
            routes.release()
            return
        }
        val capture = GuardedCapture(SpeechCapture(mode))
        turn.capture = capture
        var frames = 0
        turn.microphone = Microphone.start(canStart = {
            !turn.silenced && host().isForeground() &&
                (turn.handsFree || activeRecordingId?.let(recordingIntent::isRequested) == true)
        }, onFrame = { pcm, echoControlled ->
            if (turn !== active || turn.silenced) return@start false
            val observation = capture.useIfOpen { it.acceptFrame(pcm, echoControlled) } ?: return@start false
            if (turn !== active || turn.silenced) return@start false
            val previous = turn.observation
            turn.observation = observation
            val signal = observation.signal
            if (signal == SpeechSignal.START) {
                // Stop the speaker on the audio thread, before the ordered domain transition.
                turn.output?.stop()
            } else if (observation.pausePlayback != (previous?.pausePlayback == true)) {
                turn.output?.setPaused(observation.pausePlayback)
            }
            if (signal != SpeechSignal.NONE) queue.trySend { receiveSignal(turn, signal) }
            if (++frames % 3 == 0 || frames == 1) {
                if (turn.output == null) level = observation.level
                sendState()
            }
            signal != SpeechSignal.LIMIT_REACHED
        }, onFailure = {
            queue.trySend { if (turn === active && !turn.silenced) fail(turn, "audio_failure") }
        })
        if (turn.microphone == null) {
            turn.capture = null
            capture.close()
            routes.release()
        } else if (turn.silenced) turn.microphone?.silence()
    }

    private suspend fun receiveSignal(turn: AudioTurn, signal: SpeechSignal) {
        if (active !== turn || turn.silenced) return
        val operation = turn.operation ?: return
        when (signal) {
            SpeechSignal.START -> {
                notice = null
                if (turn.playback != null) turn.stopPlayback()
                sessionAction(turn, VoiceAction.SpeechDetected(operation))
            }
            SpeechSignal.END -> sessionAction(turn, VoiceAction.SpeechEnded(operation))
            SpeechSignal.LIMIT_REACHED -> {
                if (turn.handsFree) fail(turn, "audio_too_long")
                else {
                    routes.release()
                    updateLevel(0.0)
                }
            }
            SpeechSignal.NONE -> Unit
        }
    }

    private suspend fun sessionAction(turn: AudioTurn, action: VoiceAction) {
        host().withSession(turn.generation) { it.voice(action) }
    }

    private fun launchTurnWork(turn: AudioTurn, work: suspend (SessionHandle) -> Unit) {
        val playback = turn.playback
        turn.work = scope.launch {
            val ownJob = coroutineContext.job
            try { host().withSession(turn.generation, work) }
            catch (error: Exception) {
                if (isActive) queue.trySend {
                    if (active !== turn || turn.silenced || turn.work !== ownJob || turn.playback != playback) return@trySend
                    val code = failureCode(error)
                    val transient = code in setOf("refused", "timed_out", "interrupted", "at_capacity", "protocol", "empty_message")
                    if (transient && turn.handsFree && playback != null && host().isForeground() && !muted) {
                        turn.stopPlayback()
                        notice = "playback"
                        sessionAction(turn, VoiceAction.ResumeListening(playback))
                        sendState()
                        return@trySend
                    }
                    fail(turn, code)
                }
            }
        }
    }

    private fun failureCode(error: Exception): String = when (error) {
        is BridgeException.Failed -> error.failure.code.name.lowercase()
        is CallOutputLost -> "audio_output_lost"
        else -> "audio_failure"
    }

    private suspend fun fail(turn: AudioTurn?, code: String) {
        val failedRecordingId = activeRecordingId ?: turn?.recordingId
        activeRecordingId = null
        notice = null
        stopLocal()
        turn?.operation?.let { operation ->
            runCatching { sessionAction(turn, VoiceAction.Failed(operation)) }
        }
        sendState(code, interruptedRecording = failedRecordingId)
    }

    private fun resetRoutes() {
        routes.reset()
        route = "auto"
        availableRoutes = emptyList()
    }

    private fun stopLocal(resetRoute: Boolean = false) {
        val turn = active
        active = null
        turn?.silence()
        runCatching { turn?.microphone?.close() }
        runCatching { turn?.capture?.close() }
        runCatching { turn?.output?.close() }
        if (resetRoute) resetRoutes() else routes.release()
        level = 0.0
        sendState()
    }

    private suspend fun interrupt(id: String, mute: Boolean) {
        if (generation != null && generation != id) return
        activeRecordingId = null
        muted = mute
        notice = null
        if (!mute) generation = null
        stopLocal(resetRoute = !mute)
        host().withSession(id) { it.voice(VoiceAction.Interrupt) }
    }

    fun suspendAudio(error: String? = null) {
        val interrupted = recordingIntent.clear()
        epoch.incrementAndGet()
        active?.silence()
        queue.trySend {
            val previous = generation
            generation = null
            activeRecordingId = null
            speechNamespace = null
            notice = null
            muted = false
            stopLocal(resetRoute = true)
            if (previous != null) runCatching { host().withSession(previous) { it.voice(VoiceAction.Interrupt) } }
            if (error != null || interrupted != null) sendState(error, interrupted)
        }
    }

    suspend fun shutdown() {
        suspendAudio()
        queue.close()
        consumer.join()
        scope.coroutineContext[Job]?.children?.toList()?.forEach { it.cancelAndJoin() }
        scope.cancel()
    }

    private fun updateLevel(value: Double) {
        level = value
        sendState()
    }

    // Audio device queries cross Binder. A level change does not change the route.
    private fun updateRoutes(current: String, available: List<AudioRoute>) {
        route = current
        availableRoutes = available.map { mapOf("id" to it.id, "name" to it.name) }
        sendState()
    }

    private fun sendState(error: String? = null, interruptedRecording: String? = null) {
        val state = mutableMapOf<String, Any>("level" to level, "muted" to muted,
            "route" to route,
            "routes" to availableRoutes)
        val turn = active
        if (muted || (turn?.handsFree == true && !turn.silenced)) {
            generation?.let { state["callGeneration"] = it }
        }
        turn?.previewOwner?.let { state["previewOwner"] = it }
        turn?.observation?.let {
            state["inputLevel"] = it.level
            state["elapsedMs"] = it.elapsedMs.toInt()
            state["limitMs"] = it.limitMs.toInt()
        }
        state["playing"] = turn?.playing == true
        activeRecordingId?.let { state["recordingId"] = it }
        if (turn?.handsFree == true) notice?.let { state["notice"] = it }
        if (error != null) state["error"] = error
        if (interruptedRecording != null) state["interruptedRecording"] = interruptedRecording
        notify(state)
    }
}
