// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

package dev.omachine.roamie.bridge

import android.app.Application
import dev.omachine.roamie.bridge.CallDiagnostics.Event
import dev.omachine.roamie.audio.AudioRoute
import dev.omachine.roamie.audio.AudioRouteMode
import dev.omachine.roamie.audio.AudioRoutes
import dev.omachine.roamie.audio.CallOutputLost
import dev.omachine.roamie.audio.Microphone
import dev.omachine.roamie.audio.SpeechOutput
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicLong
import java.util.concurrent.atomic.AtomicReference
import kotlinx.coroutines.*
import kotlinx.coroutines.channels.Channel
import uniffi.o_machine_roamie_ffi.*

/** The queue owns session transitions and UI state. The microphone and writer
 * share only the interruption decision in CallPlayback and bounded call events. */
internal class VoiceCoordinator(
    context: Application,
    private val host: () -> RuntimeHost,
    private val notify: (Map<String, Any>) -> Unit,
) : AudioSink {
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    private val queue = Channel<suspend () -> Unit>(Channel.UNLIMITED)
    private val epoch = AtomicLong()
    private val preferences = context.getSharedPreferences("roamie.speech", 0)
    private val routes = AudioRoutes(context) { loss ->
        suspendAudio(if (loss == AudioRoutes.Loss.OUTPUT) HostFailureCode.AUDIO_OUTPUT_LOST else HostFailureCode.AUDIO_INTERRUPTED)
    }
    val recordingIntent = RecordingIntent()
    @Volatile var diagnostics: CallDiagnostics? = null
        private set

    // Owned exclusively by `queue` consumer (except `activeRef` read for fast silence).
    private val activeRef = AtomicReference<ActiveAudio?>(null)
    private var speechNamespace: String? = null
    @Volatile private var generation: String? = null
    private var activeRecordingId: String? = null
    private var startEpoch: Long? = null
    @Volatile private var callPhase = CallPhase.IDLE
    private var callTrace: CallDiagnostics? = null
    private var notice: String? = null
    private var routeId = "auto"
    private var availableRoutes: List<Map<String, String>> = emptyList()
    private var level = 0.0

    // Conflated audio-thread -> queue meter handoffs (never call `notify` off `queue`).
    private class PendingObservation(val owner: ActiveAudio, val observation: CaptureObservation)
    private class PendingPlaybackMeter(val owner: ActiveAudio, val playbackOp: String?, val value: Double)
    private val pendingObservation = AtomicReference<PendingObservation?>(null)
    private val observationScheduled = AtomicBoolean(false)
    private val pendingPlaybackMeter = AtomicReference<PendingPlaybackMeter?>(null)
    private val playbackMeterScheduled = AtomicBoolean(false)

    private var active: ActiveAudio?
        get() = activeRef.get()
        set(value) { activeRef.set(value) }

    private val consumer: Job

    init {
        scope.launch {
            routes.observe { current, available ->
                val call = activeRef.get() as? ActiveAudio.HandsFreeCall ?: return@observe
                queue.trySend {
                    if (active === call && !call.silenced) updateRoutes(current, available)
                }
            }
        }
        consumer = scope.launch {
            for (work in queue) {
                try { work() }
                catch (error: Exception) {
                    val current = active
                    if (isActive && current?.silenced != true) fail(current, failureCode(error))
                }
            }
        }
    }

    override fun dispatch(request: AudioRequest) {
        if (!queue.trySend { applyEffect(request) }.isSuccess) {
            throw BridgeException.Failed(Failure(FailureCode.CLOSED, RecoveryAction.STOP, null))
        }
    }

    private suspend fun <T> serialized(work: suspend () -> T): T {
        val result = CompletableDeferred<T>()
        if (!queue.trySend {
                try { result.complete(work()) }
                catch (error: Exception) { result.completeExceptionally(error) }
            }.isSuccess) throw HostFailure(HostFailureCode.CLOSED)
        return result.await()
    }

    suspend fun command(
        id: String,
        command: String,
        argument: String,
        requireMicrophone: suspend () -> Unit,
    ) {
        if (command == "cancel" || command == "stop" || command == "mute") {
            if (command == "mute" && (generation != id || callPhase == CallPhase.IDLE)) return
            if (generation != null && generation != id) return
            epoch.incrementAndGet()
            activeRef.get()?.takeIf { it.generation == id }?.silence()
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
                if (generation != id || callPhase == CallPhase.IDLE) throw HostFailure(HostFailureCode.STALE_SESSION)
                try {
                    val options = routes.select(argument)
                    if (callPhase == CallPhase.MUTED) updateRoutes(argument, options)
                } catch (_: CallOutputLost) {
                    fail(active, HostFailureCode.AUDIO_OUTPUT_LOST.wire)
                }
            }
            return
        }
        if (command == "finish_recording" || command == "cancel_recording") {
            serialized {
                if (generation != id || activeRecordingId != argument) {
                    throw HostFailure(HostFailureCode.CANCELLED)
                }
                activeRecordingId = null
                if (command == "cancel_recording") {
                    interrupt(id, false)
                } else {
                    host().withSession(id) { session ->
                        val hold = active as? ActiveAudio.HoldRecording
                        if (hold == null || hold.capture == null) {
                            // The finger lifted before the microphone opened.
                            session.voice(VoiceAction.Interrupt)
                            throw HostFailure(HostFailureCode.AUDIO_EMPTY)
                        }
                        session.voice(VoiceAction.Finish(hold.operation))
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
            else -> throw HostFailure(HostFailureCode.UNAVAILABLE)
        }
        val conversation = command == "hands_free" || command == "unmute"
        val recordingId = argument.takeIf { command == "dictation" || command == "audio_message" }
        if (recordingId != null && !recordingIntent.isRequested(recordingId)) {
            throw HostFailure(HostFailureCode.CANCELLED)
        }
        // Capture the attempt before waiting for permission or the remote service.
        // Hangup must invalidate both waits, including an unmute after a long pause.
        val beforeStart = epoch.get()
        val expected = beforeStart + 1
        val newCall = if (command == "hands_free") CallDiagnostics() else null
        serialized {
            checkStart(beforeStart, recordingId)
            if (command == "unmute") {
                if (generation != id || callPhase != CallPhase.MUTED || callTrace == null) {
                    throw HostFailure(HostFailureCode.CANCELLED)
                }
            } else if (callPhase != CallPhase.IDLE || (conversation && activeRecordingId != null)) {
                throw HostFailure(HostFailureCode.CANCELLED)
            }
            if (!epoch.compareAndSet(beforeStart, expected)) throw HostFailure(HostFailureCode.CANCELLED)
            if (!conversation) return@serialized
            if (newCall != null) {
                val reading = active as? ActiveAudio.ManualPlayback
                if (active != null && reading == null && active?.isPreview != true) {
                    throw HostFailure(HostFailureCode.AUDIO_FAILURE)
                }
                if (active != null) {
                    generation = null
                    stopLocal(resetRoute = true)
                    if (reading != null) sessionAction(reading, VoiceAction.Interrupt)
                    checkStart(expected, null)
                }
                callTrace = newCall
            }
            callTrace?.record(if (command == "unmute") Event.UNMUTED else Event.START)
            startEpoch = null
            generation = id
            callPhase = CallPhase.STARTING
            notice = null
            sendState()
        }
        try {
            if (start is VoiceAction.Start) {
                requireMicrophone()
                checkStart(expected, recordingId)
            }
            host().withSession(id) { session ->
                if (newCall != null) {
                    val instance = session.pairingInstanceId()
                    serialized {
                        checkStart(expected, null)
                        newCall.bindToPairing(instance)
                        diagnostics = newCall
                    }
                }
                val speech = if (command == "audio_message") null else session.resolveSpeech(preferredSpeech(session))
                serialized {
                    checkStart(expected, recordingId)
                    if (active?.isPreview == true) stopLocal()
                    host().speechTarget = speech
                    host().refreshPermissions()
                    checkStart(expected, recordingId)
                    session.voice(start)
                    if (epoch.get() != expected || !host().isForeground() ||
                        (recordingId != null && !recordingIntent.isRequested(recordingId))) {
                        runCatching { session.voice(VoiceAction.Interrupt) }
                        throw HostFailure(HostFailureCode.CANCELLED)
                    }
                    if (command == "hands_free") resetRoutes()
                    startEpoch = expected
                    activeRecordingId = recordingId
                    generation = id
                    speechNamespace = speech?.namespace
                    notice = null
                    if (conversation) callPhase = CallPhase.STARTING
                    sendState()
                }
            }
        } catch (error: Exception) {
            if (conversation) {
                runCatching {
                    serialized {
                        if (epoch.get() == expected) {
                            callTrace?.record(Event.FAILED)
                            callPhase = if (command == "unmute") CallPhase.MUTED else CallPhase.IDLE
                            if (callPhase == CallPhase.IDLE) generation = null
                            sendState()
                        }
                    }
                }
            }
            throw error
        }
    }

    private fun checkStart(expected: Long, recordingId: String?) {
        if (recordingId != null && !recordingIntent.isRequested(recordingId)) {
            throw HostFailure(HostFailureCode.CANCELLED)
        }
        if (epoch.get() != expected || !host().isForeground()) {
            throw HostFailure(HostFailureCode.CANCELLED)
        }
    }

    fun preferredSpeech(session: SessionHandle): String? = preferences.getString(selectionKey(session), null)

    suspend fun selectSpeech(session: SessionHandle, namespace: String?) = serialized {
        if (active != null) throw HostFailure(HostFailureCode.AUDIO_FAILURE)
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
        if (!host().isForeground() || callPhase != CallPhase.IDLE || (active != null && active?.isPreview != true)) {
            throw HostFailure(HostFailureCode.AUDIO_FAILURE)
        }
        host().withSession(id) { session ->
            if (session.voiceSnapshot().mode != null) throw HostFailure(HostFailureCode.AUDIO_FAILURE)
        }
        if (!host().isForeground()) throw HostFailure(HostFailureCode.CANCELLED)
        stopLocal()
        activeRecordingId = null
        generation = id
        val preview = ActiveAudio.VoicePreview(id, owner)
        active = preview
        // Stop must be available while the provider is still synthesizing.
        sendState()
        preview.workJob = scope.launch {
            val ownJob = coroutineContext.job
            try {
                host().withSession(id) { session ->
                    val wave = session.previewVoice(namespace, voice, chinese, revision, synthesisSpeed)
                    val output = prepareOutput(preview, operation = null)
                    output.play(wave)
                    output.drain()
                }
                queue.trySend { if (active === preview) stopLocal() }
            } catch (error: Exception) {
                if (isActive) queue.trySend {
                    if (active === preview && !preview.silenced && preview.workJob === ownJob) {
                        fail(preview, failureCode(error))
                    }
                }
            }
        }
    }

    private suspend fun applyEffect(request: AudioRequest) {
        val id = request.sessionId.generation
        if (generation != id) return
        when (val effect = request.effect) {
            VoiceEffect.StopAudio -> {
                // Retiring a manual reading enqueues its stop before the new capture is admitted.
                if (callPhase == CallPhase.STARTING && startEpoch == null && active == null) return
                startEpoch = null
                if (active?.isPreview != true) {
                    if (callPhase != CallPhase.MUTED) {
                        if (callPhase != CallPhase.IDLE) callTrace?.record(Event.SUSPENDED)
                        callPhase = CallPhase.IDLE
                        generation = null
                    }
                    stopLocal()
                }
                val recordingId = activeRecordingId ?: return
                // A queued stop may precede the start of a newer recording. Release
                // the old hardware first, then check which capture the worker owns.
                val capture = host().withSession(id) { it.voiceSnapshot().capture }
                if (capture !is VoiceCaptureState.Listening) {
                    activeRecordingId = null
                    if (recordingIntent.clear(recordingId) != null) {
                        sendState(HostFailureCode.AUDIO_INTERRUPTED.wire, recordingId)
                    }
                }
            }
            is VoiceEffect.StopCapture -> {
                // This host never opts into background playback.
                val call = active as? ActiveAudio.HandsFreeCall ?: return
                if (call.captureOperation == effect.operationId) interrupt(id, false)
            }
            is VoiceEffect.StartCapture -> {
                if (!host().isForeground() || callPhase == CallPhase.MUTED) return
                val expected = startEpoch ?: return
                if (epoch.get() != expected) return
                val voice = host().withSession(id) { it.voiceSnapshot() }
                val listening = voice.capture as? VoiceCaptureState.Listening ?: return
                if (listening.operationId != effect.operationId || epoch.get() != expected ||
                    !host().isForeground() || callPhase == CallPhase.MUTED) return
                val handsFree = voice.mode == VoiceInteractionMode.HANDS_FREE
                if (!handsFree && activeRecordingId?.let(recordingIntent::isRequested) != true) return
                val mode = if (handsFree) CaptureMode.HANDS_FREE else CaptureMode.HOLD
                val rawCapture = host().withSession(id) { it.openCapture(effect.operationId, mode) }
                if (epoch.get() != expected || !host().isForeground() || callPhase == CallPhase.MUTED) {
                    rawCapture.discard()
                    rawCapture.close()
                    return
                }
                stopLocal()
                val guarded = GuardedCapture(rawCapture)
                if (handsFree) {
                    val call = ActiveAudio.HandsFreeCall(id, effect.operationId, checkNotNull(callTrace))
                    call.capture = guarded
                    active = call
                    callPhase = CallPhase.ACTIVE
                    sendState()
                    startMicrophone(call, guarded)
                } else {
                    val recordingId = activeRecordingId
                    if (recordingId == null) {
                        guarded.close()
                        return
                    }
                    val hold = ActiveAudio.HoldRecording(id, effect.operationId, recordingId)
                    hold.capture = guarded
                    active = hold
                    startMicrophone(hold, guarded)
                }
            }
            is VoiceEffect.TranscribeUtterance -> {
                if (!host().isForeground() || callPhase != CallPhase.ACTIVE) return
                val call = (active as? ActiveAudio.HandsFreeCall)
                    ?.takeIf { it.captureOperation == effect.captureId && !it.silenced } ?: return
                val namespace = speechNamespace ?: throw HostFailure(HostFailureCode.SPEECH_UNAVAILABLE)
                val operation = effect.operationId
                call.diagnostics.record(Event.TRANSCRIBING)
                call.recognitionJob?.cancel()
                call.recognitionOperation = operation
                call.recognitionJob = scope.launch {
                    val ownJob = coroutineContext.job
                    try {
                        val outcome = host().withSession(id) { session ->
                            session.transcribeUtterance(namespace, operation, localId())
                        }
                        queue.trySend {
                            if (active !== call || call.silenced || call.recognitionJob !== ownJob ||
                                call.recognitionOperation != operation) return@trySend
                            call.recognitionOperation = null
                            call.recognitionJob = null
                            when (outcome) {
                                UtteranceOutcome.ENQUEUED -> {
                                    call.diagnostics.record(Event.WAITING)
                                    notice = null
                                    sendState()
                                }
                                UtteranceOutcome.SKIPPED -> {
                                    call.diagnostics.record(Event.NO_TRANSCRIPT)
                                    notice = "recognition"
                                    sendState()
                                }
                                UtteranceOutcome.AWAITING_CONTINUATION,
                                UtteranceOutcome.ALREADY_DISCARDED -> Unit
                            }
                        }
                    } catch (error: Exception) {
                        if (isActive) queue.trySend {
                            if (active !== call || call.silenced || call.recognitionJob !== ownJob ||
                                call.recognitionOperation != operation) return@trySend
                            call.recognitionOperation = null
                            call.recognitionJob = null
                            fail(call, failureCode(error))
                        }
                    }
                }
            }
            is VoiceEffect.FinishCapture -> {
                if (!host().isForeground() || callPhase == CallPhase.MUTED) return
                val hold = (active as? ActiveAudio.HoldRecording)
                    ?.takeIf { it.operation == effect.operationId && !it.silenced } ?: return
                val microphone = hold.microphone ?: throw HostFailure(HostFailureCode.AUDIO_FAILURE)
                hold.microphone = null
                if (!microphone.stopAndAwait()) {
                    fail(hold, HostFailureCode.AUDIO_FAILURE.wire)
                    return
                }
                val capture = hold.capture ?: throw HostFailure(HostFailureCode.AUDIO_FAILURE)
                hold.capture = null
                hold.observation = null
                val data = try {
                    capture.finishAndClose { it.finishWave() }
                } catch (error: BridgeException.Failed) {
                    if (error.failure.code != FailureCode.INVALID_ATTACHMENT) throw error
                    fail(hold, HostFailureCode.AUDIO_EMPTY.wire)
                    return
                }
                routes.release()
                level = 0.0
                sendState()
                val namespace = speechNamespace
                hold.workJob = scope.launch {
                    val ownJob = coroutineContext.job
                    try {
                        host().withSession(id) { session ->
                            try {
                                if (effect.inputFormat == VoiceInputFormat.AUDIO_MESSAGE) {
                                    val recording = StagedAttachment(localId(), localId(), "audio/wav", "voice.wav", data)
                                    session.submitRecording(effect.operationId, recording)
                                } else {
                                    val target = namespace ?: throw HostFailure(HostFailureCode.SPEECH_UNAVAILABLE)
                                    val text = session.recognizeCapture(target, effect.operationId, data)
                                    currentCoroutineContext().ensureActive()
                                    session.submitTranscript(effect.operationId, localId(), text)
                                }
                            } finally { data.fill(0) }
                        }
                        queue.trySend { if (active === hold) stopLocal() }
                    } catch (error: Exception) {
                        if (isActive) queue.trySend {
                            if (active === hold && !hold.silenced && hold.workJob === ownJob) {
                                fail(hold, failureCode(error))
                            }
                        }
                    }
                }
            }
            is VoiceEffect.PlayReply -> {
                if (!host().isForeground() || callPhase == CallPhase.MUTED) return
                val voice = host().withSession(id) { it.voiceSnapshot() }
                val playback = voice.playback as? SpeechPlaybackState.Playing ?: return
                if (playback.operationId != effect.operationId || !host().isForeground() ||
                    callPhase == CallPhase.MUTED) return
                val namespace = speechNamespace ?: throw HostFailure(HostFailureCode.SPEECH_UNAVAILABLE)
                val operation = effect.operationId
                if (voice.mode == VoiceInteractionMode.HANDS_FREE) {
                    val call = (active as? ActiveAudio.HandsFreeCall)?.takeIf { !it.silenced } ?: return
                    call.diagnostics.record(Event.REPLY)
                    if (!call.playback.prepare(call.capture ?: return)) {
                        call.diagnostics.record(Event.INTERRUPTED)
                        return
                    }
                    call.playbackOperation = operation
                    call.playbackJob = scope.launch {
                        val ownJob = coroutineContext.job
                        try {
                            host().withSession(id) { session ->
                                session.prepareReading(namespace, operation).use { reading ->
                                    val output = prepareOutput(call, operation)
                                    call.diagnostics.record(Event.SYNTHESIZING)
                                    playReading(reading, output, call.diagnostics)
                                }
                            }
                            queue.trySend {
                                if (active !== call || call.silenced || call.playbackJob !== ownJob ||
                                    call.playbackOperation != operation || call.playback.interrupted) return@trySend
                                call.diagnostics.record(Event.FINISHED)
                                stopPlayback(call)
                                sessionAction(call, VoiceAction.PlaybackFinished(operation))
                            }
                        } catch (error: Exception) {
                            if (isActive) queue.trySend {
                                if (active !== call || call.silenced || call.playbackJob !== ownJob ||
                                    call.playbackOperation != operation || call.playback.interrupted) return@trySend
                                if (error is BridgeException.Failed && host().isForeground() &&
                                    callPhase == CallPhase.ACTIVE) {
                                    val recovered = runCatching {
                                        host().withSession(id) {
                                            it.recoverFailedPlayback(operation, error.failure.code)
                                        }
                                    }.getOrDefault(false)
                                    if (recovered) {
                                        call.diagnostics.record(Event.READING_FAILED)
                                        notice = "playback"
                                        stopPlayback(call)
                                        return@trySend
                                    }
                                }
                                fail(call, failureCode(error))
                            }
                        }
                    }
                } else {
                    stopLocal()
                    val manual = ActiveAudio.ManualPlayback(id, operation)
                    active = manual
                    manual.workJob = scope.launch {
                        val ownJob = coroutineContext.job
                        try {
                            host().withSession(id) { session ->
                                session.prepareReading(namespace, operation).use { reading ->
                                    val output = prepareOutput(manual, operation)
                                    playReading(reading, output)
                                }
                            }
                            queue.trySend {
                                if (active !== manual || manual.silenced) return@trySend
                                stopLocal()
                                sessionAction(manual, VoiceAction.PlaybackFinished(operation))
                            }
                        } catch (error: Exception) {
                            if (isActive) queue.trySend {
                                if (active === manual && !manual.silenced && manual.workJob === ownJob) {
                                    fail(manual, failureCode(error))
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    /** Only this queue can change ownership. Stop can still silence the owner
     * while Binder is acquiring focus or constructing the track. */
    private suspend fun prepareOutput(owner: ActiveAudio, operation: String?): SpeechOutput = serialized {
        val current = active ?: throw CancellationException()
        val call = owner as? ActiveAudio.HandsFreeCall
        if (current !== owner || current.silenced || !host().isForeground()) throw CancellationException()
        if (call != null && (call.playbackOperation != operation || call.playback.interrupted)) {
            throw CancellationException()
        }
        if (call == null) routes.acquire(AudioRouteMode.MEDIA_PLAYBACK)
        val player = SpeechOutput(
            callRoutes = if (call == null) null else routes,
            onOutput = { name -> call?.diagnostics?.record(Event.OUTPUT, name) },
            onStart = call?.playback?.let { it::started },
            onMeter = { value -> schedulePlaybackMeter(owner, operation, value) },
        )
        val attached = !current.silenced && host().isForeground() && when (current) {
            is ActiveAudio.HandsFreeCall -> current.playback.attach(player, checkNotNull(current.playbackJob))
            is ActiveAudio.ManualPlayback -> {
                current.output = player
                true
            }
            is ActiveAudio.VoicePreview -> {
                current.output = player
                true
            }
            is ActiveAudio.HoldRecording -> false
        }
        if (!attached) {
            player.close()
            throw CancellationException()
        }
        player
    }

    private fun schedulePlaybackMeter(owner: ActiveAudio, playbackOp: String?, value: Double) {
        pendingPlaybackMeter.set(PendingPlaybackMeter(owner, playbackOp, value))
        if (playbackMeterScheduled.compareAndSet(false, true)) {
            queue.trySend { flushPlaybackMeter() }
        }
    }

    private fun flushPlaybackMeter() {
        playbackMeterScheduled.set(false)
        val pending = pendingPlaybackMeter.getAndSet(null) ?: return
        val current = active ?: return
        if (current.silenced) return
        when (current) {
            is ActiveAudio.HandsFreeCall -> {
                if (current !== pending.owner || current.playbackOperation != pending.playbackOp) return
                if (current.playback.interrupted) return
                current.playing = true
                updateLevel(pending.value)
            }
            is ActiveAudio.ManualPlayback -> {
                if (current !== pending.owner) return
                current.playing = true
                updateLevel(pending.value)
            }
            is ActiveAudio.VoicePreview -> {
                if (current !== pending.owner) return
                current.playing = true
                updateLevel(pending.value)
            }
            is ActiveAudio.HoldRecording -> Unit
        }
    }

    private fun scheduleObservation(owner: ActiveAudio, observation: CaptureObservation) {
        pendingObservation.set(PendingObservation(owner, observation))
        if (observationScheduled.compareAndSet(false, true)) {
            queue.trySend { flushObservation() }
        }
    }

    private fun flushObservation() {
        observationScheduled.set(false)
        val pending = pendingObservation.getAndSet(null) ?: return
        val current = active ?: return
        if (current !== pending.owner || current.silenced) return
        when (current) {
            is ActiveAudio.HandsFreeCall -> {
                if (current.observation == null) current.diagnostics.record(Event.READY)
                current.observation = pending.observation
                if (current.playbackOperation == null) level = pending.observation.level
                sendState()
            }
            is ActiveAudio.HoldRecording -> {
                current.observation = pending.observation
                level = pending.observation.level
                sendState()
            }
            else -> Unit
        }
    }

    private suspend fun startMicrophone(owner: ActiveAudio, capture: GuardedCapture<SpeechCapture>) {
        val handsFree = owner is ActiveAudio.HandsFreeCall
        routes.acquire(if (handsFree) AudioRouteMode.CALL else AudioRouteMode.HOLD_CAPTURE)
        // An interruption may have arrived while Android was moving the route.
        if (owner.silenced || !host().isForeground()) {
            routes.release()
            capture.close()
            return
        }
        val call = owner as? ActiveAudio.HandsFreeCall
        val frames = InputFrames(
            capture = capture,
            playback = call?.playback,
            onSignal = { observation ->
                queue.trySend { receiveSignal(owner, observation) }
            },
            onObservation = { observation ->
                scheduleObservation(owner, observation)
            },
        )
        val holdRecordingId = (owner as? ActiveAudio.HoldRecording)?.recordingId
        val microphone = Microphone.start(canStart = {
            !owner.silenced && host().isForeground() &&
                (handsFree || holdRecordingId?.let(recordingIntent::isRequested) == true)
        }, onFrame = { pcm, echoControlled ->
            if (activeRef.get() !== owner || owner.silenced) return@start false
            frames.accept(pcm, echoControlled)
        }, onFailure = {
            queue.trySend {
                if (active === owner && !owner.silenced) {
                    fail(owner, HostFailureCode.AUDIO_FAILURE.wire)
                }
            }
        })
        if (microphone == null) {
            when (owner) {
                is ActiveAudio.HandsFreeCall -> owner.capture = null
                is ActiveAudio.HoldRecording -> owner.capture = null
                else -> Unit
            }
            capture.close()
            routes.release()
        } else {
            when (owner) {
                is ActiveAudio.HandsFreeCall -> owner.microphone = microphone
                is ActiveAudio.HoldRecording -> owner.microphone = microphone
                else -> Unit
            }
            if (owner.silenced) microphone.silence()
        }
    }

    private suspend fun receiveSignal(owner: ActiveAudio, observation: CaptureObservation) {
        if (active !== owner || owner.silenced) return
        when (owner) {
            is ActiveAudio.HandsFreeCall -> {
                owner.observation = observation
                if (owner.playbackOperation == null) level = observation.level
                when (observation.signal) {
                    SpeechSignal.START -> {
                        notice = null
                        owner.diagnostics.record(Event.SPEECH)
                        if (owner.playbackOperation != null) {
                            owner.diagnostics.record(Event.INTERRUPTED)
                            stopPlayback(owner)
                        } else sendState()
                        sessionAction(owner, VoiceAction.SpeechDetected(owner.captureOperation))
                    }
                    SpeechSignal.END -> {
                        sendState()
                        sessionAction(owner, VoiceAction.SpeechEnded(owner.captureOperation))
                    }
                    SpeechSignal.LIMIT_REACHED -> fail(owner, HostFailureCode.AUDIO_TOO_LONG.wire)
                    SpeechSignal.NONE -> Unit
                }
            }
            is ActiveAudio.HoldRecording -> {
                owner.observation = observation
                level = observation.level
                when (observation.signal) {
                    SpeechSignal.START -> {
                        sendState()
                        sessionAction(owner, VoiceAction.SpeechDetected(owner.operation))
                    }
                    SpeechSignal.LIMIT_REACHED -> {
                        routes.release()
                        updateLevel(0.0)
                    }
                    SpeechSignal.END, SpeechSignal.NONE -> Unit
                }
            }
            else -> Unit
        }
    }

    private fun stopPlayback(call: ActiveAudio.HandsFreeCall) {
        call.cancelPlayback()
        level = call.observation?.level ?: 0.0
        sendState()
    }

    private suspend fun sessionAction(owner: ActiveAudio, action: VoiceAction) {
        host().withSession(owner.generation) { it.voice(action) }
    }

    private fun failureCode(error: Exception): String = when (error) {
        is HostFailure -> error.code
        is BridgeException.Failed -> error.failure.code.name.lowercase()
        is CallOutputLost -> HostFailureCode.AUDIO_OUTPUT_LOST.wire
        else -> HostFailureCode.AUDIO_FAILURE.wire
    }

    private suspend fun fail(owner: ActiveAudio?, code: String) {
        epoch.incrementAndGet()
        if (callPhase != CallPhase.IDLE) {
            callTrace?.record(if (code == HostFailureCode.AUDIO_OUTPUT_LOST.wire) Event.OUTPUT_LOST else Event.FAILED)
        }
        val failedRecordingId = activeRecordingId ?: owner?.recordingId
        activeRecordingId = null
        notice = null
        startEpoch = null
        callPhase = CallPhase.IDLE
        generation = null
        stopLocal(resetRoute = true)
        owner?.failureOperation?.let { operation ->
            runCatching { sessionAction(owner, VoiceAction.Failed(operation)) }
        }
        sendState(code, interruptedRecording = failedRecordingId)
    }

    private fun resetRoutes() {
        routes.reset()
        routeId = "auto"
        availableRoutes = emptyList()
    }

    private fun stopLocal(resetRoute: Boolean = false) {
        val previous = active
        active = null
        pendingObservation.set(null)
        pendingPlaybackMeter.set(null)
        previous?.silence()
        previous?.closeHardware()
        if (resetRoute) resetRoutes() else routes.release()
        level = 0.0
        sendState()
    }

    private suspend fun interrupt(id: String, mute: Boolean) {
        if (generation != null && generation != id) return
        if (mute && (generation != id || callPhase == CallPhase.IDLE)) return
        activeRecordingId = null
        startEpoch = null
        notice = null
        if (callPhase != CallPhase.IDLE) callTrace?.record(if (mute) Event.MUTED else Event.ENDED)
        if (mute && callTrace != null && callTrace === diagnostics) {
            callPhase = CallPhase.MUTED
            generation = id
        } else {
            callPhase = CallPhase.IDLE
            generation = null
        }
        stopLocal(resetRoute = callPhase == CallPhase.IDLE)
        host().withSession(id) { it.voice(VoiceAction.Interrupt) }
    }

    fun suspendAudio(error: HostFailureCode? = null) {
        val interrupted = recordingIntent.clear()
        epoch.incrementAndGet()
        activeRef.get()?.silence()
        queue.trySend {
            val previous = generation
            if (callPhase != CallPhase.IDLE) {
                callTrace?.record(if (error == HostFailureCode.AUDIO_OUTPUT_LOST) Event.OUTPUT_LOST else Event.SUSPENDED)
            }
            generation = null
            activeRecordingId = null
            speechNamespace = null
            startEpoch = null
            notice = null
            callPhase = CallPhase.IDLE
            stopLocal(resetRoute = true)
            if (previous != null) {
                runCatching { host().withSession(previous) { it.voice(VoiceAction.Interrupt) } }
            }
            if (error != null || interrupted != null) sendState(error?.wire, interrupted)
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
        if (routeId != current || availableRoutes.isEmpty()) {
            callTrace?.record(
                Event.ROUTE, available.firstOrNull { it.id == current }?.name ?: "auto",
            )
        }
        routeId = current
        availableRoutes = available.map { mapOf("id" to it.id, "name" to it.name) }
        sendState()
    }

    private fun sendState(error: String? = null, interruptedRecording: String? = null) {
        val state = mutableMapOf<String, Any>(
            "level" to level,
            "muted" to (callPhase == CallPhase.MUTED),
            "route" to routeId,
            "routes" to availableRoutes,
        )
        val current = active
        if (callPhase != CallPhase.IDLE) {
            generation?.let { state["callGeneration"] = it }
        }
        current?.previewOwner?.let { state["previewOwner"] = it }
        current?.observation?.let {
            state["inputLevel"] = it.level
            state["elapsedMs"] = it.elapsedMs.toInt()
            state["limitMs"] = it.limitMs.toInt()
        }
        state["playing"] = current?.playing == true
        activeRecordingId?.let { state["recordingId"] = it }
        if (callPhase == CallPhase.ACTIVE) notice?.let { state["notice"] = it }
        if (error != null) state["error"] = error
        if (interruptedRecording != null) state["interruptedRecording"] = interruptedRecording
        notify(state)
    }
}
