// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import Foundation
import RoamieNativeAudio
import o_machine_roamie_ffi

/// Serializes local transitions. Speech requests and playout run outside the
/// inbox, so an interruption can immediately cancel either operation.
@MainActor
final class VoiceCoordinator {
    let inbox = VoiceInbox()
    nonisolated let recordingIntent: RecordingIntent
    private let host: RuntimeHost
    private let device: any VoiceHardware
    private let preferences: UserDefaults
    private var consumer: Task<Void, Never>?
    private var active: VoiceTurn?
    private var generation: String?
    private var activeRecordingId: String?
    private var speechNamespace: String?
    private var epoch = UUID()
    private var muted = false
    private var notice: String?
    private var level = 0.0
    var publish: (([String: Any]) -> Void)?

    init(host: RuntimeHost, device: any VoiceHardware, preferences: UserDefaults = .standard,
         recordingIntent: RecordingIntent = RecordingIntent()) {
        self.recordingIntent = recordingIntent
        self.host = host
        self.preferences = preferences
        self.device = device
        device.onChange = { [weak self] in self?.sendState() }
        device.onInterruption = { [weak self] in self?.suspendAudio(error: .audioInterrupted) }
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
            epoch = UUID()
            if generation == id { stopLocal(resetRoute: action != "mute") }
            try await inbox.submit { [self] in
                guard generation == nil || generation == id else { throw HostFailure.staleSession }
                activeRecordingId = nil
                muted = action == "mute"
                notice = nil
                if !muted { generation = nil }
                stopLocal(resetRoute: !muted)
                try await session.voice(action: .interrupt)
            }
        case "stop_preview":
            try await inbox.submit { [self] in
                if generation == id, active?.previewOwner == argument { stopLocal() }
            }
        case "route":
            try await inbox.submit { [self] in
                guard generation == id else { throw HostFailure.staleSession }
                try device.select(argument)
            }
        case "finish_recording", "cancel_recording":
            try await inbox.submit { [self] in
                guard generation == id, activeRecordingId == argument else { throw HostFailure.cancelled }
                activeRecordingId = nil
                if action == "cancel_recording" {
                    stopLocal(resetRoute: true)
                    try await session.voice(action: .interrupt)
                } else {
                    guard let turn = active, let operation = turn.operation, turn.capture != nil else {
                        // The finger lifted before the microphone opened.
                        try await session.voice(action: .interrupt)
                        throw HostFailure.audioEmpty
                    }
                    try await session.voice(action: .finish(operationId: operation))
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

        let attempt = UUID()
        epoch = attempt
        if conversation || pushToTalk {
            try await requireMicrophone()
            try checkStart(attempt, session: session, recordingId: pushToTalk ? argument : nil)
        }
        let service = action == "audio_message" ? nil : try await session.resolveSpeech(preferred: preferredSpeech(session))
        try await inbox.submit { [self] in
            try checkStart(attempt, session: session, recordingId: pushToTalk ? argument : nil)
            if active?.preview == true { stopLocal() }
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
            activeRecordingId = pushToTalk ? argument : nil
            generation = session.id().generation
            speechNamespace = service?.namespace
            notice = nil
            muted = false
            sendState()
        }
    }

    private func checkStart(_ attempt: UUID, session: SessionHandle, recordingId: String?) throws {
        guard attempt == epoch, host.state.application == .foreground,
              recordingId.map(recordingIntent.isRequested) ?? true else { throw HostFailure.cancelled }
        _ = try host.session(session.id().generation)
    }

    func preview(_ session: SessionHandle, owner: String, namespace: String, voice: String,
                 chinese: Bool, revision: String, synthesisSpeed: Double?) async throws {
        let attempt = UUID()
        epoch = attempt
        try await inbox.submit { [self] in
            try checkStart(attempt, session: session, recordingId: nil)
            guard active?.preview != false, try await session.voiceSnapshot().mode == nil else {
                throw HostFailure.audioFailure
            }
            try checkStart(attempt, session: session, recordingId: nil)
            stopLocal()
            activeRecordingId = nil
            generation = session.id().generation
            let turn = VoiceTurn(session: session, operation: nil, previewOwner: owner)
            active = turn
            sendState()
            launchTurnWork(turn) { [self] in
                let wave = try await session.previewVoice(namespace: namespace, voice: voice, chinese: chinese,
                                                          revision: revision, synthesisSpeed: synthesisSpeed)
                try prepareDevice(turn, play: true, capture: nil)
                try await play(wave, turn: turn)
                if active === turn { stopLocal() }
            }
        }
    }

    private func apply(_ request: AudioRequest) async throws {
        let id = request.sessionId.generation
        guard generation == id else { return }
        if request.effect == .stopAudio {
            if active?.preview != true { stopLocal() }
            guard let recordingId = activeRecordingId else { return }
            // An older stop may be queued ahead of a new capture on this session.
            let snapshot = try await host.session(id).voiceSnapshot()
            if case .listening = snapshot.capture { return }
            guard activeRecordingId == recordingId else { return }
            activeRecordingId = nil
            if recordingIntent.clear(recordingId) != nil {
                sendState(HostFailure.audioInterrupted, interruptedRecording: recordingId)
            }
            return
        }
        guard host.state.application == .foreground, !muted else { return }
        let session = try host.session(id)
        switch request.effect {
        case .startCapture(let operation, _):
            let attempt = epoch
            let voice = try await session.voiceSnapshot()
            guard case .listening(let current, _) = voice.capture, current == operation,
                  epoch == attempt, generation == id, host.state.application == .foreground else { return }
            let handsFree = voice.mode == .handsFree
            if !handsFree, activeRecordingId.map(recordingIntent.isRequested) != true { return }
            stopLocal()
            let turn = VoiceTurn(session: session, operation: operation, handsFree: handsFree,
                                 recordingId: handsFree ? nil : activeRecordingId)
            active = turn
            if handsFree { sendState() }
            try prepareDevice(turn, play: handsFree, capture: handsFree ? .handsFree : .hold)
        case .transcribeUtterance(let operation, let captureId):
            guard let turn = active, turn.operation == captureId, let capture = turn.capture else { return }
            guard let speechNamespace else { throw HostFailure.speechUnavailable }
            launchTurnWork(turn) { [self] in
                let accepted = try await session.transcribeUtterance(
                    namespace: speechNamespace, operationId: operation,
                    localMessageId: localIdentifier(), capture: capture)
                if !accepted, active === turn {
                    notice = "recognition"
                    sendState()
                }
            }
        case .finishCapture(let operation, let format):
            guard let turn = active, operation == turn.operation, let capture = turn.capture else { return }
            device.stop(resetRoute: false)
            level = 0
            turn.capture = nil
            turn.observation = nil
            sendState()
            let wave: Data
            do { wave = try capture.finishWave() }
            catch BridgeError.Failed(let failure) where failure.code == .invalidAttachment {
                throw HostFailure.audioEmpty
            }
            let speech = speechNamespace
            launchTurnWork(turn) { [self] in
                if format == .audioMessage {
                    let recording = StagedAttachment(localMessageId: localIdentifier(), attachmentId: localIdentifier(),
                        mime: "audio/wav", name: "voice.wav", content: wave)
                    _ = try await session.submitRecording(operationId: operation, recording: recording)
                } else {
                    guard let speech else { throw HostFailure.speechUnavailable }
                    let text = try await session.recognizeCapture(namespace: speech, operationId: operation, audio: wave)
                    try Task.checkCancellation()
                    guard active === turn else { return }
                    _ = try await session.submitTranscript(operationId: operation, localMessageId: localIdentifier(),
                        text: text)
                }
                if active === turn { stopLocal() }
            }
        case .playReply(let operation, _):
            let voice = try await session.voiceSnapshot()
            guard case .playing(let current, _) = voice.playback, current == operation,
                  generation == id, host.state.application == .foreground else { return }
            guard let speechNamespace else { throw HostFailure.speechUnavailable }
            let turn: VoiceTurn
            if voice.mode == .handsFree {
                guard let call = active, call.handsFree, call.capture?.preparePlayback() == true else { return }
                turn = call
            } else {
                stopLocal()
                turn = VoiceTurn(session: session, operation: operation)
                active = turn
            }
            turn.playback = operation
            launchTurnWork(turn) { [self] in
                let reading = try await session.prepareReading(namespace: speechNamespace, operationId: operation)
                if !turn.handsFree { try prepareDevice(turn, play: true, capture: nil) }
                try await playReading(reading, turn: turn)
                inbox.enqueue { [weak self] in
                    guard let self, self.active === turn, turn.playback == operation else { return }
                    if turn.handsFree { self.stopPlayback(turn) }
                    else { self.stopLocal() }
                    do { try await session.voice(action: .playbackFinished(operationId: operation)) }
                    catch {
                        if self.active === turn { await self.fail(error) }
                    }
                }
            }
        case .stopAudio: break
        }
    }

    private func prepareDevice(_ turn: VoiceTurn, play: Bool, capture mode: CaptureMode?) throws {
        try Task.checkCancellation()
        guard active === turn, host.state.application == .foreground else { throw HostFailure.cancelled }
        let token = turn.id
        let input: InputHandler?
        if let mode {
            let capture = SpeechCapture(mode: mode)
            turn.capture = capture
            let frames = InputFrames(capture: capture) { [weak self, inbox] observation in
                inbox.enqueue { [weak self] in
                    guard let self, let current = self.active, current.id == token, current.capture != nil else { return }
                    let wasPaused = current.observation?.pausePlayback ?? false
                    current.observation = observation
                    if current.playback != nil {
                        if observation.signal != .start && observation.pausePlayback != wasPaused {
                            self.device.setPlaybackPaused(observation.pausePlayback)
                        }
                        self.sendState()
                    } else {
                        self.meter(observation.level)
                    }
                    if observation.signal != .none {
                        do { try await self.receive(observation.signal, turn: current) }
                        catch { if self.active === current { await self.fail(error) } }
                    }
                }
            }
            input = { try frames.accept($0, echoControlled: $1) }
        } else { input = nil }
        let routeMode: AudioRouteMode = if turn.handsFree {
            .call
        } else if mode != nil {
            .holdCapture
        } else {
            .mediaPlayback
        }
        do {
            try device.start(playing: play, mode: routeMode, onFrame: input) { [weak self, inbox] in
                inbox.enqueue { [weak self] in
                    guard let self, self.active?.id == token else { return }
                    await self.fail(HostFailure.audioFailure)
                }
            }
        } catch is CallOutputLost { throw HostFailure.audioOutputLost }
        catch { throw HostFailure.audioFailure }
        sendState()
    }

    private func stopPlayback(_ turn: VoiceTurn) {
        turn.task?.cancel()
        turn.task = nil
        turn.playback = nil
        turn.playing = false
        device.stopPlayback()
        turn.capture?.playbackFinished()
        meter(turn.observation?.level ?? 0)
    }

    private func receive(_ signal: SpeechSignal, turn: VoiceTurn) async throws {
        guard let operation = turn.operation else { return }
        switch signal {
        case .start:
            notice = nil
            if turn.playback != nil { stopPlayback(turn) }
            try await turn.session.voice(action: .speechDetected(operationId: operation))
        case .limitReached:
            if turn.handsFree { throw HostFailure.audioTooLong }
            device.stop(resetRoute: false)
            meter(0)
        case .end:
            try await turn.session.voice(action: .speechEnded(operationId: operation))
        case .none: break
        }
    }

    private func launchTurnWork(_ turn: VoiceTurn, work: @escaping @MainActor () async throws -> Void) {
        let playback = turn.playback
        turn.task = Task { [weak self] in
            do {
                try Task.checkCancellation()
                try await work()
            } catch {
                if Task.isCancelled { return }
                self?.inbox.enqueue { [weak self] in
                    guard let self, self.active === turn, turn.playback == playback else { return }
                    let code = HostFailure.code(for: error)
                    let transient = ["refused", "timed_out", "interrupted", "at_capacity", "protocol", "empty_message"]
                    if transient.contains(code), turn.handsFree, let playback,
                       self.host.state.application == .foreground, !self.muted {
                        self.notice = "playback"
                        self.stopPlayback(turn)
                        do {
                            try await turn.session.voice(action: .resumeListening(operationId: playback))
                            return
                        } catch {
                            self.notice = nil
                        }
                    }
                    await self.fail(error)
                }
            }
        }
    }

    /// Fetch one block ahead. Leaving the scope cancels the pending pull.
    private func playReading(_ reading: SpeechReading, turn: VoiceTurn) async throws {
        var pending = try await reading.nextWave()
        while let wave = pending {
            try Task.checkCancellation()
            async let next = reading.nextWave()
            try await play(wave, turn: turn)
            pending = try await next
        }
    }

    private func play(_ wave: Data, turn: VoiceTurn) async throws {
        try Task.checkCancellation()
        guard active === turn else { throw HostFailure.cancelled }
        do {
            let operation = turn.playback
            try await device.play(wave) { [weak self] value in
                if self?.active === turn, turn.playback == operation {
                    if !turn.playing { turn.capture?.playbackStarted() }
                    turn.playing = true
                    self?.meter(value)
                }
            }
        } catch { throw HostFailure.audioFailure }
    }

    private func fail(_ error: Error) async {
        let failedRecordingId = activeRecordingId ?? active?.recordingId
        activeRecordingId = nil
        notice = nil
        let previous = active
        stopLocal()
        if let previous, let operation = previous.operation {
            try? await previous.session.voice(action: .failed(operationId: operation))
        }
        sendState(error, interruptedRecording: failedRecordingId)
    }

    private func stopLocal(resetRoute: Bool = false) {
        let turn = active
        active = nil
        turn?.capture?.discard()
        turn?.task?.cancel()
        device.stop(resetRoute: resetRoute)
        level = 0
        sendState()
    }

    func suspendAudio(error: HostFailure? = nil, preservePermissionRequest: Bool = false) {
        let interrupted = recordingIntent.clear()
        if !preservePermissionRequest { epoch = UUID() }
        let previous = generation
        generation = nil
        activeRecordingId = nil
        speechNamespace = nil
        notice = nil
        muted = false
        stopLocal(resetRoute: true)
        if let previous, let session = try? host.session(previous) {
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
            "level": level, "muted": muted,
            "route": device.currentRoute,
            "routes": device.availableRoutes.map { ["id": $0.id, "name": $0.name] }
        ]
        if muted || active?.handsFree == true, let generation { state["callGeneration"] = generation }
        if let owner = active?.previewOwner { state["previewOwner"] = owner }
        if let observation = active?.observation {
            state["inputLevel"] = observation.level
            state["elapsedMs"] = Int(observation.elapsedMs)
            state["limitMs"] = Int(observation.limitMs)
        }
        state["playing"] = active?.playing == true
        if let activeRecordingId { state["recordingId"] = activeRecordingId }
        if active?.handsFree == true, let notice { state["notice"] = notice }
        if let error { state["error"] = HostFailure.code(for: error) }
        if let interruptedRecording { state["interruptedRecording"] = interruptedRecording }
        publish?(state)
    }
}
