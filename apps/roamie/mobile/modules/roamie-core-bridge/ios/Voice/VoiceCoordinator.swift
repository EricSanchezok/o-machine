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
    nonisolated let hold: HoldGesture
    private let host: RuntimeHost
    private let device: any VoiceHardware
    private let preferences: UserDefaults
    private var consumer: Task<Void, Never>?
    private var active: VoiceTurn?
    private var generation: String?
    private var namespace: String?
    private var epoch = UUID()
    private var muted = false
    private var handsFree = false
    private var level = 0.0
    var publish: (([String: Any]) -> Void)?

    init(host: RuntimeHost, device: any VoiceHardware, preferences: UserDefaults = .standard,
         hold: HoldGesture = HoldGesture()) {
        self.hold = hold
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

    func preferred(_ session: SessionHandle) -> String? {
        preferences.string(forKey: selectionKey(session))
    }

    func select(_ session: SessionHandle, namespace: String?) throws {
        guard active == nil else { throw HostFailure.audioFailure }
        preferences.set(namespace, forKey: selectionKey(session))
    }

    func command(generation id: String, action: String, argument: String) async throws {
        let session = try host.session(id)
        switch action {
        case "mute", "stop", "cancel":
            epoch = UUID()
            if generation == id { stopLocal(resetRoute: action != "mute") }
            try await inbox.submit { [self] in
                guard generation == nil || generation == id else { throw HostFailure.staleSession }
                muted = action == "mute"
                if !muted { generation = nil }
                stopLocal(resetRoute: !muted)
                try await session.voice(action: .interrupt)
            }
        case "route":
            guard generation == id else { throw HostFailure.staleSession }
            try device.select(argument)
        case "finish":
            try await inbox.submit {
                guard case .listening(let operation, _) = try await session.snapshot().voice.capture else {
                    throw HostFailure.audioFailure
                }
                try await session.voice(action: .finish(operationId: operation))
            }
        default:
            try await start(session, action: action, argument: argument)
        }
    }

    private func start(_ session: SessionHandle, action: String, argument: String) async throws {
        let request: VoiceAction
        let pushToTalk = action == "dictation" || action == "audio_message"
        let conversation = action == "hands_free" || action == "unmute"
        if pushToTalk {
            guard hold.isHeld(argument) else { throw HostFailure.cancelled }
            request = .start(mode: .pushToTalk, format: action == "dictation" ? .dictation : .audioMessage)
        } else if conversation {
            request = .start(mode: .handsFree, format: .dictation)
        } else if action == "read" {
            request = .play(eventId: argument)
        } else { throw HostFailure.unavailable }

        let attempt = UUID()
        epoch = attempt
        let service = action == "audio_message" ? nil : try await session.resolveSpeech(preferred: preferred(session))
        try await inbox.submit { [self] in
            try checkStart(attempt, session: session, holdToken: pushToTalk ? argument : nil)
            if active?.preview == true { stopLocal() }
            let capability: SpeechAvailability = service == nil ? .unavailable : .onlineOnly
            try await host.update {
                $0.device.voice.recognition = capability
                $0.device.voice.playback = capability
            }
            try checkStart(attempt, session: session, holdToken: pushToTalk ? argument : nil)
            try await session.voice(action: request)
            guard attempt == epoch, host.state.application == .foreground else {
                try? await session.voice(action: .interrupt)
                throw HostFailure.cancelled
            }
            generation = session.id().generation
            namespace = service
            muted = false
            handsFree = conversation
            sendState()
        }
    }

    private func checkStart(_ attempt: UUID, session: SessionHandle, holdToken: String?) throws {
        guard attempt == epoch, host.state.application == .foreground,
              holdToken.map(hold.isHeld) ?? true else { throw HostFailure.cancelled }
        _ = try host.session(session.id().generation)
    }

    func preview(_ session: SessionHandle, namespace: String, voice: String, chinese: Bool) async throws {
        let attempt = UUID()
        epoch = attempt
        try await inbox.submit { [self] in
            try checkStart(attempt, session: session, holdToken: nil)
            guard active?.preview != false, try await session.snapshot().voice.mode == nil else {
                throw HostFailure.audioFailure
            }
            try checkStart(attempt, session: session, holdToken: nil)
            stopLocal()
            generation = session.id().generation
            let turn = VoiceTurn(session: session, operation: nil)
            active = turn
            sendState()
            perform(turn) { [self] in
                let wave = try await session.previewVoice(namespace: namespace, voice: voice, chinese: chinese)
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
            return
        }
        guard host.state.application == .foreground, !muted else { return }
        let session = try host.session(id)
        switch request.effect {
        case .startCapture(let operation, _):
            if let turn = active, turn.interrupted {
                turn.operation = operation
                turn.interrupted = false
                if turn.endedBeforeAdoption {
                    turn.endedBeforeAdoption = false
                    try await session.voice(action: .speechEnded(operationId: operation))
                }
                return
            }
            stopLocal()
            let turn = VoiceTurn(session: session, operation: operation)
            active = turn
            try prepareDevice(turn, play: false, capture: handsFree ? .handsFree : .hold)
        case .finishCapture(let operation, let format):
            guard let turn = active, operation == turn.operation, let capture = turn.capture else { return }
            device.stop(resetRoute: false)
            level = 0
            turn.capture = nil
            sendState()
            let wave: Data
            do { wave = try capture.finishWave() }
            catch BridgeError.Failed(let failure) where failure.code == .invalidAttachment {
                throw HostFailure.audioEmpty
            }
            let speech = namespace
            perform(turn) { [self] in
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
            stopLocal()
            let turn = VoiceTurn(session: session, operation: operation)
            active = turn
            guard let namespace else { throw HostFailure.speechUnavailable }
            perform(turn) { [self] in
                let reading = try await session.prepareReading(namespace: namespace, operationId: operation)
                try prepareDevice(turn, play: true, capture: reading.handsFree() ? .bargeIn : nil)
                try await playReading(reading, turn: turn)
                inbox.enqueue { [weak self] in
                    guard let self, self.active === turn, !turn.interrupted, turn.operation == operation else { return }
                    self.stopLocal()
                    do { try await session.voice(action: .playbackFinished(operationId: operation)) }
                    catch { self.sendState(error) }
                }
            }
        case .stopAudio: break
        }
    }

    private func prepareDevice(_ turn: VoiceTurn, play: Bool, capture mode: CaptureMode?) throws {
        try Task.checkCancellation()
        guard active === turn, host.state.application == .foreground else { throw HostFailure.cancelled }
        let token = turn.id
        let initialOperation = turn.operation
        let input: InputHandler?
        if let mode {
            let capture = SpeechCapture(mode: mode)
            turn.capture = capture
            let frames = InputFrames(capture: capture) { [weak self, inbox] signal, level in
                inbox.enqueue { [weak self] in
                    guard let self, let current = self.active, current.id == token else { return }
                    if signal == .none {
                        if !play || current.operation != initialOperation { self.meter(level) }
                    } else {
                        do { try await self.receive(signal, turn: current, mode: mode) }
                        catch { if self.active === current { await self.fail(error) } }
                    }
                }
            }
            input = { try frames.accept($0, echoControlled: $1) }
        } else { input = nil }
        do {
            try device.start(playing: play, onFrame: input) { [weak self, inbox] in
                inbox.enqueue { [weak self] in
                    guard let self, self.active?.id == token else { return }
                    await self.fail(HostFailure.audioFailure)
                }
            }
        } catch { throw HostFailure.audioFailure }
        sendState()
    }

    private func receive(_ signal: SpeechSignal, turn: VoiceTurn, mode: CaptureMode) async throws {
        guard let operation = turn.operation else { return }
        switch signal {
        case .start where mode == .bargeIn:
            turn.interrupted = true
            device.stopPlayback()
            turn.task?.cancel()
            turn.task = nil
            try await turn.session.voice(action: .speechDuringPlayback(operationId: operation))
        case .start:
            try await turn.session.voice(action: .speechDetected(operationId: operation))
        case .end where turn.interrupted:
            // A busy worker can deliver StartCapture after the input has already ended.
            turn.endedBeforeAdoption = true
        case .end:
            try await turn.session.voice(action: .speechEnded(operationId: operation))
        case .timeout: throw HostFailure.audioTimeout
        case .tooLong: throw HostFailure.audioLimit
        case .none: break
        }
    }

    private func perform(_ turn: VoiceTurn, work: @escaping @MainActor () async throws -> Void) {
        turn.task = Task { [weak self] in
            do {
                try Task.checkCancellation()
                try await work()
            } catch {
                if Task.isCancelled { return }
                self?.inbox.enqueue { [weak self] in
                    guard self?.active === turn, !turn.interrupted else { return }
                    await self?.fail(error)
                }
            }
        }
    }

    /// Fetch one part ahead of playout. Exiting the group cancels any pending part.
    private func playReading(_ reading: SpeechReading, turn: VoiceTurn) async throws {
        let count = reading.partCount()
        guard count > 0 else { throw HostFailure.audioFailure }
        try await withThrowingTaskGroup(of: Data.self) { parts in
            parts.addTask { try await reading.synthesizePart(index: 0) }
            for index in 0..<count {
                try Task.checkCancellation()
                guard let wave = try await parts.next() else { throw HostFailure.audioFailure }
                if index + 1 < count { parts.addTask { try await reading.synthesizePart(index: index + 1) } }
                try await play(wave, turn: turn)
            }
        }
    }

    private func play(_ wave: Data, turn: VoiceTurn) async throws {
        try Task.checkCancellation()
        guard active === turn, !turn.interrupted else { throw HostFailure.cancelled }
        do {
            try await device.play(wave) { [weak self] value in
                if self?.active === turn, !turn.interrupted { self?.meter(value) }
            }
        } catch { throw HostFailure.audioFailure }
    }

    private func fail(_ error: Error) async {
        let previous = active
        stopLocal()
        if let previous, let operation = previous.operation {
            try? await previous.session.voice(action: .failed(operationId: operation))
        }
        sendState(error)
    }

    private func stopLocal(resetRoute: Bool = false) {
        let turn = active
        active = nil
        turn?.task?.cancel()
        device.stop(resetRoute: resetRoute)
        turn?.capture?.discard()
        level = 0
        sendState()
    }

    func suspendAudio(error: HostFailure? = nil) {
        hold.set(nil)
        epoch = UUID()
        let previous = generation
        generation = nil
        namespace = nil
        muted = false
        handsFree = false
        stopLocal(resetRoute: true)
        if let previous, let session = try? host.session(previous) {
            inbox.enqueue { try? await session.voice(action: .interrupt) }
        }
        if let error { sendState(error) }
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

    private func sendState(_ error: Error? = nil) {
        var state: [String: Any] = [
            "level": level, "muted": muted, "preview": active?.preview == true,
            "route": device.currentRoute,
            "routes": device.availableRoutes.map { ["id": $0.id, "name": $0.name] }
        ]
        if let error { state["error"] = HostFailure.code(for: error) }
        publish?(state)
    }
}
