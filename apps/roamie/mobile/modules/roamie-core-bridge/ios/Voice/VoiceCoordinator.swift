// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import Foundation
import RoamieNativeAudio
import o_machine_roamie_ffi

/// Serializes local voice transitions. Speech requests and playout run outside
/// the inbox so interruptions cancel promptly while state mutations remain ordered.
@MainActor
final class VoiceCoordinator {
    let inbox = VoiceInbox()
    private(set) var diagnostics: CallDiagnostics?
    private var callTrace: CallDiagnostics?
    nonisolated let recordingIntent: RecordingIntent
    private let host: RuntimeHost
    private let device: any VoiceHardware
    private let preferences: UserDefaults
    private var consumer: Task<Void, Never>?
    private var active: ActiveAudio?
    private var generation: String?
    private var activeRecordingId: String?
    private var speechNamespace: String?
    private var epoch = UUID()
    private var startEpoch: UUID?
    private var callPhase: CallPhase = .idle
    private var notice: String?
    private var level = 0.0
    var publish: (([String: Any]) -> Void)?

    init(host: RuntimeHost, device: any VoiceHardware, preferences: UserDefaults = .standard,
         recordingIntent: RecordingIntent = RecordingIntent()) {
        self.recordingIntent = recordingIntent
        self.host = host
        self.preferences = preferences
        self.device = device
        device.onChange = { [weak self] in
            guard let self else { return }
            if self.callPhase != .idle && !self.device.availableRoutes.isEmpty {
                self.callTrace?.record(.route, category: self.device.outputCategory)
                if case .handsFree(let call) = self.active, call.playing {
                    call.diagnostics.record(.output, category: self.device.outputCategory)
                }
            }
            self.sendState()
        }
        device.onInterruption = { [weak self] reason in
            self?.suspendAudio(error: reason == .outputLost ? .audioOutputLost : .audioInterrupted)
        }
        consumer = Task { [weak self, inbox] in
            for await event in inbox.events {
                switch event {
                case .effect(let request):
                    do { try await self?.apply(request) }
                    catch { await self?.fail(error) }
                case .work(let action): await action()
                }
            }
        }
    }

    private func selectionKey(_ session: SessionHandle) -> String {
        let channel = session.id().channel
        return "speech/\(channel.machineId)/\(channel.sourceId)"
    }

    func preferredSpeech(_ session: SessionHandle) -> String? {
        preferences.string(forKey: selectionKey(session))
    }

    func selectSpeech(_ session: SessionHandle, namespace: String?) throws {
        guard active == nil else { throw HostFailure.audioFailure }
        preferences.set(namespace, forKey: selectionKey(session))
    }

    func command(generation id: String, action: String, argument: String,
                 requireMicrophone: @MainActor () async throws -> Void) async throws {
        let session = try host.session(id)
        switch action {
        case "mute", "stop", "cancel":
            if action == "mute" && (generation != id || callPhase == .idle) { return }
            epoch = UUID()
            startEpoch = nil
            if generation == id { stopLocal(resetRoute: action != "mute") }
            try await inbox.submit { [self] in
                guard generation == nil || generation == id else { throw HostFailure.staleSession }
                if action == "mute" && (generation != id || callPhase == .idle) { return }
                let mute = action == "mute" && callTrace != nil && callTrace === diagnostics
                if callPhase != .idle { callTrace?.record(mute ? .muted : .ended) }
                activeRecordingId = nil
                notice = nil
                startEpoch = nil
                callPhase = mute ? .muted : .idle
                generation = mute ? id : nil
                stopLocal(resetRoute: !mute)
                try await session.voice(action: .interrupt)
            }
        case "stop_preview":
            try await inbox.submit { [self] in
                if generation == id, active?.previewOwner == argument { stopLocal() }
            }
        case "route":
            try await inbox.submit { [self] in
                guard generation == id, callPhase != .idle else { throw HostFailure.staleSession }
                do { try device.select(argument) }
                catch is CallOutputLost { suspendAudio(error: .audioOutputLost) }
            }
        case "finish_recording", "cancel_recording":
            try await inbox.submit { [self] in
                guard generation == id, activeRecordingId == argument else { throw HostFailure.cancelled }
                activeRecordingId = nil
                if action == "cancel_recording" {
                    stopLocal(resetRoute: true)
                    try await session.voice(action: .interrupt)
                } else {
                    guard case .hold(let hold) = active, hold.capture != nil else {
                        // The finger lifted before the microphone opened.
                        try await session.voice(action: .interrupt)
                        throw HostFailure.audioEmpty
                    }
                    try await session.voice(action: .finish(operationId: hold.operation))
                }
            }
        default:
            try await start(session, action: action, argument: argument, requireMicrophone: requireMicrophone)
        }
    }

    private func start(_ session: SessionHandle, action: String, argument: String,
                       requireMicrophone: @MainActor () async throws -> Void) async throws {
        let request: VoiceAction
        let pushToTalk = action == "dictation" || action == "audio_message"
        let conversation = action == "hands_free" || action == "unmute"
        if pushToTalk {
            guard recordingIntent.isRequested(argument) else { throw HostFailure.cancelled }
            request = .start(mode: .pushToTalk, format: action == "dictation" ? .dictation : .audioMessage)
        } else if conversation {
            request = .start(mode: .handsFree, format: .dictation)
        } else if action == "read" {
            request = .play(eventId: argument)
        } else { throw HostFailure.unavailable }

        let id = session.id().generation
        let beforeStart = epoch
        let attempt = UUID()
        let newCall = action == "hands_free" ? CallDiagnostics() : nil
        try await inbox.submit { [self] in
            try checkStart(beforeStart, session: session, recordingId: pushToTalk ? argument : nil)
            if action == "unmute" {
                guard generation == id, callPhase == .muted, callTrace != nil else { throw HostFailure.cancelled }
            } else {
                guard callPhase == .idle, !conversation || activeRecordingId == nil else { throw HostFailure.cancelled }
            }
            epoch = attempt
            guard conversation else { return }
            if let newCall {
                if case .playback(let reading) = active {
                    generation = nil
                    stopLocal(resetRoute: true)
                    try await reading.session.voice(action: .interrupt)
                    try checkStart(attempt, session: session, recordingId: nil)
                } else if active?.isPreview == true {
                    generation = nil
                    stopLocal(resetRoute: true)
                } else if active != nil {
                    throw HostFailure.audioFailure
                }
                callTrace = newCall
            }
            callTrace?.record(action == "unmute" ? .unmuted : .start)
            startEpoch = nil
            generation = id
            callPhase = .starting
            notice = nil
            sendState()
        }
        do {
            if conversation || pushToTalk {
                try await requireMicrophone()
                try checkStart(attempt, session: session, recordingId: pushToTalk ? argument : nil)
            }
            if let newCall {
                let instance = try await session.pairingInstanceId()
                try await inbox.submit { [self] in
                    try checkStart(attempt, session: session, recordingId: nil)
                    newCall.bindToPairing(instance)
                    diagnostics = newCall
                }
            }
            let service = action == "audio_message" ? nil : try await session.resolveSpeech(preferred: preferredSpeech(session))
            try await inbox.submit { [self] in
                try checkStart(attempt, session: session, recordingId: pushToTalk ? argument : nil)
                if active?.isPreview == true { stopLocal() }
                try await host.update {
                    $0.device.voice.recognition = service?.recognition ?? .unavailable
                    $0.device.voice.playback = service?.playback ?? .unavailable
                }
                try checkStart(attempt, session: session, recordingId: pushToTalk ? argument : nil)
                try await session.voice(action: request)
                do {
                    try checkStart(attempt, session: session, recordingId: pushToTalk ? argument : nil)
                } catch {
                    try? await session.voice(action: .interrupt)
                    throw HostFailure.cancelled
                }
                if action == "hands_free" { device.stop(resetRoute: true) }
                startEpoch = attempt
                activeRecordingId = pushToTalk ? argument : nil
                generation = id
                speechNamespace = service?.namespace
                notice = nil
                if conversation { callPhase = .starting }
                sendState()
            }
        } catch {
            if conversation {
                try? await inbox.submit { [self] in
                    guard epoch == attempt else { return }
                    callTrace?.record(.failed)
                    callPhase = action == "unmute" ? .muted : .idle
                    if callPhase == .idle { generation = nil }
                    sendState()
                }
            }
            throw error
        }
    }

    private func checkStart(_ attempt: UUID, session: SessionHandle, recordingId: String?) throws {
        guard attempt == epoch, host.state.application == .foreground,
              recordingId.map(recordingIntent.isRequested) ?? true else { throw HostFailure.cancelled }
        _ = try host.session(session.id().generation)
    }

    func preview(_ session: SessionHandle, owner: String, namespace: String, voice: String,
                 chinese: Bool, revision: String, synthesisSpeed: Double?) async throws {
        let attempt = epoch
        try await inbox.submit { [self] in
            try checkStart(attempt, session: session, recordingId: nil)
            guard callPhase == .idle, active == nil || active?.isPreview == true,
                  try await session.voiceSnapshot().mode == nil else {
                throw HostFailure.audioFailure
            }
            try checkStart(attempt, session: session, recordingId: nil)
            stopLocal()
            activeRecordingId = nil
            generation = session.id().generation
            let preview = VoicePreview(session: session, owner: owner)
            let entry = ActiveAudio.preview(preview)
            active = entry
            sendState()
            preview.task = Task { [weak self] in
                do {
                    try Task.checkCancellation()
                    let wave = try await session.previewVoice(
                        namespace: namespace, voice: voice, chinese: chinese,
                        revision: revision, synthesisSpeed: synthesisSpeed
                    )
                    guard let self else { return }
                    try await self.inbox.submit { [self] in
                        guard self.active?.id == preview.id, !preview.silenced else { throw HostFailure.cancelled }
                        try self.prepareOutputDevice(entry)
                    }
                    try await self.play(wave, ownerId: preview.id, playbackOperation: nil)
                    try await self.device.drain()
                    self.inbox.enqueue { [weak self] in
                        if self?.active?.id == preview.id { self?.stopLocal() }
                    }
                } catch {
                    if Task.isCancelled { return }
                    self?.inbox.enqueue { [weak self] in
                        guard let self, self.active?.id == preview.id, !preview.silenced else { return }
                        await self.fail(error)
                    }
                }
            }
        }
    }

    private func apply(_ request: AudioRequest) async throws {
        let id = request.sessionId.generation
        guard generation == id else { return }
        switch request.effect {
        case .stopAudio:
            if callPhase == .starting && startEpoch == nil && active == nil { return }
            startEpoch = nil
            if active?.isPreview != true {
                if callPhase != .muted {
                    if callPhase != .idle { callTrace?.record(.suspended) }
                    callPhase = .idle
                    generation = nil
                }
                stopLocal()
            }
            guard let recordingId = activeRecordingId else { return }
            let snapshot = try await host.session(id).voiceSnapshot()
            if case .listening = snapshot.capture { return }
            guard activeRecordingId == recordingId else { return }
            activeRecordingId = nil
            if recordingIntent.clear(recordingId) != nil {
                sendState(HostFailure.audioInterrupted, interruptedRecording: recordingId)
            }
        case .stopCapture(let operation):
            // This host never opts into background playback.
            guard case .handsFree(let call) = active, call.captureOperation == operation else { return }
            suspendAudio()
        case .startCapture(let operation, _):
            guard host.state.application == .foreground, callPhase != .muted,
                  let expected = startEpoch, epoch == expected else { return }
            let session = try host.session(id)
            let voice = try await session.voiceSnapshot()
            guard case .listening(let current, _) = voice.capture, current == operation,
                  epoch == expected, generation == id, host.state.application == .foreground,
                  callPhase != .muted else { return }
            let handsFree = voice.mode == .handsFree
            if !handsFree, activeRecordingId.map(recordingIntent.isRequested) != true { return }
            let mode: CaptureMode = handsFree ? .handsFree : .hold
            let capture = try await session.openCapture(operationId: operation, mode: mode)
            guard epoch == expected, generation == id, host.state.application == .foreground,
                  callPhase != .muted else {
                capture.discard()
                return
            }
            stopLocal()
            if handsFree {
                guard let diagnostics = callTrace else { throw HostFailure.cancelled }
                let call = HandsFreeCall(session: session, captureOperation: operation, diagnostics: diagnostics)
                call.capture = capture
                active = .handsFree(call)
                callPhase = .active
                sendState()
                try prepareCaptureDevice(for: .handsFree(call), capture: capture, mode: .call, play: true)
            } else {
                guard let recordingId = activeRecordingId else {
                    capture.discard()
                    return
                }
                let hold = HoldRecording(session: session, operation: operation, recordingId: recordingId)
                hold.capture = capture
                active = .hold(hold)
                try prepareCaptureDevice(for: .hold(hold), capture: capture, mode: .holdCapture, play: false)
            }
        case .transcribeUtterance(let operation, let captureId):
            guard host.state.application == .foreground, callPhase == .active,
                  case .handsFree(let call) = active, call.captureOperation == captureId,
                  !call.silenced else { return }
            guard let speechNamespace else { throw HostFailure.speechUnavailable }
            let session = try host.session(id)
            call.recognitionTask?.cancel()
            call.diagnostics.record(.transcribing)
            call.recognitionOperation = operation
            call.recognitionTask = Task { [weak self] in
                do {
                    try Task.checkCancellation()
                    let outcome = try await session.transcribeUtterance(
                        namespace: speechNamespace, operationId: operation,
                        localMessageId: localIdentifier()
                    )
                    self?.inbox.enqueue { [weak self] in
                        guard let self, case .handsFree(let current) = self.active,
                              current.id == call.id, !current.silenced,
                              current.recognitionOperation == operation else { return }
                        current.recognitionOperation = nil
                        current.recognitionTask = nil
                        switch outcome {
                        case .enqueued:
                            current.diagnostics.record(.waiting)
                            self.notice = nil
                            self.sendState()
                        case .skipped:
                            current.diagnostics.record(.noTranscript)
                            self.notice = "recognition"
                            self.sendState()
                        case .awaitingContinuation, .alreadyDiscarded:
                            break
                        }
                    }
                } catch {
                    if Task.isCancelled { return }
                    self?.inbox.enqueue { [weak self] in
                        guard let self, case .handsFree(let current) = self.active,
                              current.id == call.id, !current.silenced,
                              current.recognitionOperation == operation else { return }
                        current.recognitionOperation = nil
                        current.recognitionTask = nil
                        await self.fail(error)
                    }
                }
            }
        case .finishCapture(let operation, let format):
            guard host.state.application == .foreground, callPhase != .muted,
                  case .hold(let hold) = active, hold.operation == operation,
                  !hold.silenced, let capture = hold.capture else { return }
            let session = try host.session(id)
            device.stop(resetRoute: false)
            level = 0
            hold.capture = nil
            hold.observation = nil
            sendState()
            let wave: Data
            do { wave = try capture.finishWave() }
            catch BridgeError.Failed(let failure) where failure.code == .invalidAttachment {
                throw HostFailure.audioEmpty
            }
            let speech = speechNamespace
            hold.task = Task { [weak self] in
                do {
                    try Task.checkCancellation()
                    if format == .audioMessage {
                        let recording = StagedAttachment(
                            localMessageId: localIdentifier(), attachmentId: localIdentifier(),
                            mime: "audio/wav", name: "voice.wav", content: wave
                        )
                        _ = try await session.submitRecording(operationId: operation, recording: recording)
                    } else {
                        guard let speech else { throw HostFailure.speechUnavailable }
                        let text = try await session.recognizeCapture(
                            namespace: speech, operationId: operation, audio: wave
                        )
                        try Task.checkCancellation()
                        _ = try await session.submitTranscript(
                            operationId: operation, localMessageId: localIdentifier(), text: text
                        )
                    }
                    self?.inbox.enqueue { [weak self] in
                        if self?.active?.id == hold.id { self?.stopLocal() }
                    }
                } catch {
                    if Task.isCancelled { return }
                    self?.inbox.enqueue { [weak self] in
                        guard let self, self.active?.id == hold.id, !hold.silenced else { return }
                        await self.fail(error)
                    }
                }
            }
        case .playReply(let operation, _):
            guard host.state.application == .foreground, callPhase != .muted else { return }
            let session = try host.session(id)
            let voice = try await session.voiceSnapshot()
            guard case .playing(let current, _) = voice.playback, current == operation,
                  generation == id, host.state.application == .foreground,
                  callPhase != .muted else { return }
            guard let speechNamespace else { throw HostFailure.speechUnavailable }
            if voice.mode == .handsFree {
                guard case .handsFree(let call) = active, !call.silenced, let capture = call.capture else { return }
                call.diagnostics.record(.reply)
                guard call.playback.prepare(capture) else {
                    call.diagnostics.record(.interrupted)
                    return
                }
                call.playbackOperation = operation
                call.playbackTask = Task { [weak self] in
                    do {
                        try Task.checkCancellation()
                        let reading = try await session.prepareReading(
                            namespace: speechNamespace, operationId: operation
                        )
                        try await self?.playReading(reading, ownerId: call.id, playbackOperation: operation, diagnostics: call.diagnostics)
                        self?.inbox.enqueue { [weak self] in
                            guard let self else { return }
                            guard self.active?.id == call.id, call.playbackOperation == operation,
                                  !call.playback.interrupted else { return }
                            call.diagnostics.record(.finished)
                            self.stopPlayback(call)
                            do { try await session.voice(action: .playbackFinished(operationId: operation)) }
                            catch { if self.active?.id == call.id { await self.fail(error) } }
                        }
                    } catch {
                        if Task.isCancelled { return }
                        self?.inbox.enqueue { [weak self] in
                            guard let self else { return }
                            if case .handsFree(let live) = self.active, live.id == call.id,
                               !live.silenced, live.playbackOperation == operation, !live.playback.interrupted {
                                if case BridgeError.Failed(let failure) = error,
                                   self.host.state.application == .foreground, self.callPhase == .active {
                                    let recovered = (try? await session.recoverFailedPlayback(
                                        operationId: operation, failure: failure.code
                                    )) ?? false
                                    if recovered {
                                        live.diagnostics.record(.readingFailed)
                                        self.notice = "playback"
                                        self.stopPlayback(live)
                                        return
                                    }
                                }
                                await self.fail(error)
                            }
                        }
                    }
                }
            } else {
                stopLocal()
                let manual = ManualPlayback(session: session, operation: operation)
                let entry = ActiveAudio.playback(manual)
                active = entry
                manual.task = Task { [weak self] in
                    do {
                        try Task.checkCancellation()
                        let reading = try await session.prepareReading(
                            namespace: speechNamespace, operationId: operation
                        )
                        guard let self else { return }
                        try await self.inbox.submit { [self] in
                            guard self.active?.id == manual.id, !manual.silenced else { throw HostFailure.cancelled }
                            try self.prepareOutputDevice(entry)
                        }
                        try await self.playReading(reading, ownerId: manual.id, playbackOperation: operation)
                        self.inbox.enqueue { [weak self] in
                            guard let self, self.active?.id == manual.id else { return }
                            self.stopLocal()
                            do { try await session.voice(action: .playbackFinished(operationId: operation)) }
                            catch { if self.active?.id == manual.id { await self.fail(error) } }
                        }
                    } catch {
                        if Task.isCancelled { return }
                        self?.inbox.enqueue { [weak self] in
                            guard let self, self.active?.id == manual.id, !manual.silenced else { return }
                            await self.fail(error)
                        }
                    }
                }
            }
        }
    }

    private func prepareOutputDevice(_ entry: ActiveAudio) throws {
        try Task.checkCancellation()
        guard active?.id == entry.id, host.state.application == .foreground else { throw HostFailure.cancelled }
        let token = entry.id
        do {
            try device.start(playing: true, mode: .mediaPlayback, onFrame: nil) { [weak self, inbox] in
                inbox.enqueue { [weak self] in
                    guard let self, self.active?.id == token else { return }
                    await self.fail(HostFailure.audioFailure)
                }
            }
        } catch is CallOutputLost { throw HostFailure.audioOutputLost }
        catch { throw HostFailure.audioFailure }
        sendState()
    }

    private func prepareCaptureDevice(
        for entry: ActiveAudio,
        capture: SpeechCapture,
        mode routeMode: AudioRouteMode,
        play: Bool
    ) throws {
        try Task.checkCancellation()
        guard active?.id == entry.id, host.state.application == .foreground else { throw HostFailure.cancelled }
        let token = entry.id
        let playback: CallPlayback?
        if case .handsFree(let call) = entry {
            playback = call.playback
            call.playback.apply = { [weak self, weak call] decision in
                guard let self, let call, self.active?.id == call.id,
                      !call.silenced, call.playbackOperation != nil else { return }
                switch decision {
                case .interrupted:
                    // The ordered start signal retires the operation and advances the conversation.
                    call.playbackTask?.cancel()
                    self.device.stopPlayback()
                case .ready, .paused:
                    call.diagnostics.record(decision == .paused ? .paused : .resumed)
                    self.device.setPlaybackPaused(decision == .paused)
                }
            }
        } else {
            playback = nil
        }
        let frames = InputFrames(
            capture: capture,
            playback: playback,
            publish: { [weak self, inbox] observation in
                inbox.enqueue { [weak self] in
                    guard let self else { return }
                    switch self.active {
                    case .handsFree(let call) where call.id == token && call.capture != nil && !call.silenced:
                        if call.observation == nil { call.diagnostics.record(.ready) }
                        call.observation = observation
                        if call.playbackOperation != nil {
                            self.sendState()
                        } else {
                            self.meter(observation.level)
                        }
                        if observation.signal != .none {
                            do { try await self.receiveHandsFree(observation.signal, call: call) }
                            catch { if self.active?.id == token { await self.fail(error) } }
                        }
                    case .hold(let hold) where hold.id == token && hold.capture != nil && !hold.silenced:
                        hold.observation = observation
                        self.meter(observation.level)
                        if observation.signal != .none {
                            do { try await self.receiveHold(observation.signal, hold: hold) }
                            catch { if self.active?.id == token { await self.fail(error) } }
                        }
                    default:
                        break
                    }
                }
            }
        )
        do {
            try device.start(playing: play, mode: routeMode, onFrame: { try frames.accept($0, echoControlled: $1) }) { [weak self, inbox] in
                inbox.enqueue { [weak self] in
                    guard let self, self.active?.id == token else { return }
                    await self.fail(HostFailure.audioFailure)
                }
            }
        } catch is CallOutputLost { throw HostFailure.audioOutputLost }
        catch { throw HostFailure.audioFailure }
        sendState()
    }

    private func stopPlayback(_ call: HandsFreeCall) {
        call.cancelPlayback()
        device.stopPlayback()
        meter(call.observation?.level ?? 0)
    }

    private func receiveHandsFree(_ signal: SpeechSignal, call: HandsFreeCall) async throws {
        switch signal {
        case .start:
            notice = nil
            call.diagnostics.record(.speech)
            if call.playbackOperation != nil {
                call.diagnostics.record(.interrupted)
                stopPlayback(call)
            }
            try await call.session.voice(action: .speechDetected(operationId: call.captureOperation))
        case .end:
            try await call.session.voice(action: .speechEnded(operationId: call.captureOperation))
        case .limitReached:
            throw HostFailure.audioTooLong
        case .none:
            break
        }
    }

    private func receiveHold(_ signal: SpeechSignal, hold: HoldRecording) async throws {
        switch signal {
        case .start:
            try await hold.session.voice(action: .speechDetected(operationId: hold.operation))
        case .limitReached:
            device.stop(resetRoute: false)
            meter(0)
        case .end, .none:
            break
        }
    }

    /// Fetch one block ahead. Leaving the scope cancels the pending pull.
    private func playReading(
        _ reading: SpeechReading, ownerId: UUID, playbackOperation: String, diagnostics: CallDiagnostics? = nil
    ) async throws {
        diagnostics?.record(.synthesizing)
        var pending = try await reading.nextWave()
        if pending != nil { diagnostics?.record(.audioReady) }
        while let wave = pending {
            try Task.checkCancellation()
            async let next = reading.nextWave()
            try await play(wave, ownerId: ownerId, playbackOperation: playbackOperation)
            pending = try await next
        }
        try Task.checkCancellation()
        try await device.drain()
    }

    private func play(_ wave: Data, ownerId: UUID, playbackOperation: String?) async throws {
        try Task.checkCancellation()
        guard matchesPlaybackOwner(ownerId: ownerId, playbackOperation: playbackOperation) else {
            throw HostFailure.cancelled
        }
        if case .handsFree(let call) = active {
            call.playback.applyPending()
            try Task.checkCancellation()
        }
        do {
            try await device.play(wave, onStart: { [weak self] in
                guard let self, case .handsFree(let call) = self.active, call.id == ownerId,
                      call.playbackOperation == playbackOperation, !call.playing, !call.playback.interrupted else { return }
                call.playback.started()
                call.diagnostics.record(.output, category: self.device.outputCategory)
                call.diagnostics.record(.playing)
                call.playing = true
            }) { [weak self] value in
                guard let self else { return }
                switch self.active {
                case .handsFree(let call) where call.id == ownerId && call.playbackOperation == playbackOperation:
                    guard !call.playback.interrupted else { return }
                    self.meter(value)
                case .playback(let manual) where manual.id == ownerId:
                    manual.playing = true
                    self.meter(value)
                case .preview(let preview) where preview.id == ownerId:
                    preview.playing = true
                    self.meter(value)
                default:
                    break
                }
            }
        } catch { throw HostFailure.audioFailure }
    }

    private func matchesPlaybackOwner(ownerId: UUID, playbackOperation: String?) -> Bool {
        switch active {
        case .handsFree(let call): call.id == ownerId && call.playbackOperation == playbackOperation
        case .playback(let manual): manual.id == ownerId
        case .preview(let preview): preview.id == ownerId
        default: false
        }
    }

    private func fail(_ error: Error) async {
        epoch = UUID()
        if callPhase != .idle {
            callTrace?.record((error as? HostFailure) == .audioOutputLost ? .outputLost : .failed)
        }
        let failedRecordingId = activeRecordingId ?? active?.recordingId
        activeRecordingId = nil
        notice = nil
        startEpoch = nil
        callPhase = .idle
        let previous = active
        generation = nil
        stopLocal(resetRoute: true)
        if let previous, let operation = previous.failureOperation {
            try? await previous.session.voice(action: .failed(operationId: operation))
        }
        sendState(error, interruptedRecording: failedRecordingId)
    }

    private func stopLocal(resetRoute: Bool = false) {
        let previous = active
        active = nil
        previous?.cancelAll()
        device.stop(resetRoute: resetRoute)
        level = 0
        sendState()
    }

    func suspendAudio(error: HostFailure? = nil, preservePermissionRequest: Bool = false) {
        let interrupted = recordingIntent.clear()
        if !preservePermissionRequest {
            epoch = UUID()
            startEpoch = nil
        }
        let preservingStartup = preservePermissionRequest && callPhase == .starting && active == nil
        let previous = generation
        if !preservingStartup {
            if callPhase != .idle { callTrace?.record(error == .audioOutputLost ? .outputLost : .suspended) }
            generation = nil
            callPhase = .idle
        }
        activeRecordingId = nil
        speechNamespace = nil
        notice = nil
        stopLocal(resetRoute: !preservingStartup)
        if !preservingStartup, let previous, let session = try? host.session(previous) {
            inbox.enqueue { try? await session.voice(action: .interrupt) }
        }
        if error != nil || interrupted != nil { sendState(error, interruptedRecording: interrupted) }
    }

    func shutdown() async {
        suspendAudio()
        inbox.close()
        await consumer?.value
        consumer = nil
    }

    private func meter(_ value: Double) {
        level = value
        sendState()
    }

    private func sendState(_ error: Error? = nil, interruptedRecording: String? = nil) {
        var state: [String: Any] = [
            "level": level,
            "muted": callPhase == .muted,
            "route": device.currentRouteID,
            "routes": device.availableRoutes.map { ["id": $0.id, "name": $0.name] }
        ]
        if callPhase != .idle, let generation { state["callGeneration"] = generation }
        if let owner = active?.previewOwner { state["previewOwner"] = owner }
        if let observation = active?.observation {
            state["inputLevel"] = observation.level
            state["elapsedMs"] = Int(observation.elapsedMs)
            state["limitMs"] = Int(observation.limitMs)
        }
        state["playing"] = active?.playing == true
        if let activeRecordingId { state["recordingId"] = activeRecordingId }
        if callPhase == .active, let notice { state["notice"] = notice }
        if let error { state["error"] = HostFailure.code(for: error) }
        if let interruptedRecording { state["interruptedRecording"] = interruptedRecording }
        publish?(state)
    }
}
