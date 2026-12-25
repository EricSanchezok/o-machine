// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import AVFAudio
import Foundation
@testable import RoamieNativeAudio
import o_machine_roamie_ffi

/// Substitute only the hardware. Feed both edges of an interruption before the
/// inbox can drain. Completing the stopped output deliberately races adoption.
@MainActor
private final class VirtualDevice: VoiceHardware {
    var availableRoutes: [AudioRoute] = []
    var currentRoute = "auto"
    var onChange: (() -> Void)?
    var onInterruption: (() -> Void)?
    var starts = 0
    var outputs = 0
    private(set) var input: InputHandler?
    private var suspended: CheckedContinuation<Void, Never>?

    func select(_ id: String) throws { currentRoute = id }
    func start(playing: Bool, mode: AudioRouteMode, onFrame: InputHandler?, onFailure: @escaping @Sendable () -> Void) throws {
        precondition(input == nil && suspended == nil)
        precondition(mode.recordsInput ? onFrame != nil : (playing && onFrame == nil))
        if onFrame != nil { starts += 1 }
        input = onFrame
    }
    func play(_ wave: Data, meter: @escaping @MainActor (Double) -> Void) async throws {
        let format = AVAudioFormat(standardFormatWithSampleRate: 24_000, channels: 1)!
        let audio = try PlaybackBuffer(wave: wave, format: format)
        precondition(!audio.meters.isEmpty && suspended == nil)
        outputs += 1
        meter(audio.meters[0])
        audio.samples.clearSamples()
        await withCheckedContinuation { suspended = $0 }
    }
    private(set) var pauses: [Bool] = []
    func setPlaybackPaused(_ paused: Bool) { pauses.append(paused) }
    func stopPlayback() {
        let previous = suspended
        suspended = nil
        previous?.resume()
    }
    func stop(resetRoute: Bool) {
        stopPlayback()
        input = nil
        if resetRoute { currentRoute = "auto" }
    }

    func speak(_ wave: Data, stopOnSilence: Bool = true) throws {
        guard let input else { throw HostFailure.audioFailure }
        let format = AVAudioFormat(standardFormatWithSampleRate: 24_000, channels: 1)!
        let sample = try PlaybackBuffer(wave: wave, format: format)
        defer { sample.samples.clearSamples() }
        let converter = try InputConverter(source: format)
        let source = sample.samples.floatChannelData![0]
        let count = Int(sample.samples.frameLength)
        let chunk = AVAudioPCMBuffer(pcmFormat: format, frameCapacity: 480)!
        chunk.frameLength = 480
        defer { chunk.clearSamples() }
        for offset in stride(from: 0, to: count + 24_000, by: 480) {
            chunk.clearSamples()
            if offset < count {
                chunk.floatChannelData![0].update(from: source + offset, count: min(480, count - offset))
            }
            if try !converter.accept(chunk, onFrame: { try input($0, true) }) {
                precondition(stopOnSilence, "A manual recording ended without a stop command")
                return
            }
        }
        if stopOnSilence { throw HostFailure.audioTimeout }
    }
}

@main
@MainActor
struct VoiceProbe {
    static func main() async {
        guard CommandLine.arguments.contains("--pairing-stdin"), let ticket = readLine() else {
            print("Supply one disposable full pairing to run the Speech probe")
            exit(2)
        }
        do { try await run(ticket) }
        catch {
            print("Swift voice failure", HostFailure.code(for: error))
            exit(1)
        }
    }

    private static func run(_ ticket: String) async throws {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: root) }
        let paths = try StorageLocation.runtime(support: root, caches: root)
        let capabilities = VoiceCapabilities(microphonePermitted: true, allowBackgroundPlayback: false,
            recognition: .unavailable, playback: .unavailable)
        let host = RuntimeHost(state: HostState(application: .foreground, network: .online,
            device: DeviceCapabilities(voice: capabilities, notificationsPermitted: false)))
        let device = VirtualDevice()
        let voice = VoiceCoordinator(host: host, device: device)
        try await host.initialize(directories: paths, vault: TestVault(), audio: voice.inbox)
        do {
            try await host.redeem(ticket)
            let session = try await connectedSession(host)
            let instance = try await session.pairingInstanceId()
            exerciseVoiceTurnTransitions(session)
            try await exercise(session, voice, device)
            try await checkNetworkInterruption(session, voice, device, host)
            await voice.shutdown()
            try await host.withPairing(instance) { runtime, pairing in
                _ = try await runtime.removePairing(pairing: pairing)
            }
            await host.shutdown()
        } catch {
            await voice.shutdown()
            await host.shutdown()
            throw error
        }
    }

    private static func exerciseVoiceTurnTransitions(_ session: SessionHandle) {
        let bargeIn = VoiceTurn(session: session, operation: "playback", handsFree: true)
        bargeIn.awaitingCapture = true
        precondition(bargeIn.endSpeech() == nil)
        precondition(bargeIn.adoptCapture("recording") == [.speechEnded(operationId: "recording")])
        precondition(bargeIn.endSpeech() == nil)

        let natural = VoiceTurn(session: session, operation: "playback", handsFree: true)
        natural.awaitingCapture = true
        precondition(natural.startSpeech() == nil)
        precondition(natural.endSpeech() == nil)
        precondition(natural.adoptCapture("next") == [
            .speechDetected(operationId: "next"),
            .speechEnded(operationId: "next"),
        ])
        precondition(natural.endSpeech() == nil)

        let afterHandoff = VoiceTurn(session: session, operation: "playback", handsFree: true)
        afterHandoff.awaitingCapture = true
        precondition(afterHandoff.adoptCapture("next").isEmpty)
        precondition(afterHandoff.startSpeech() == .speechDetected(operationId: "next"))
        precondition(afterHandoff.endSpeech() == .speechEnded(operationId: "next"))
    }

    private static func checkNetworkInterruption(_ session: SessionHandle, _ voice: VoiceCoordinator,
                                                 _ device: VirtualDevice, _ host: RuntimeHost) async throws {
        var failure: String?
        var interrupted: [String] = []
        voice.publish = { event in
            if let code = event["error"] as? String { failure = code }
            if let recording = event["interruptedRecording"] as? String { interrupted.append(recording) }
        }
        let id = session.id().generation
        voice.recordingIntent.update("offline", active: true)
        try await voice.command(generation: id, action: "dictation", argument: "offline") {}
        try await voice.inbox.submit {}
        guard device.input != nil else { throw HostFailure.audioFailure }
        let starts = device.starts
        try await host.update { $0.network = .offline }
        try await voice.inbox.submit {}
        guard failure == "audio_interrupted", interrupted == ["offline"], device.input == nil else {
            print("Missing interruption on network loss")
            throw HostFailure.audioFailure
        }
        try await host.update { $0.network = .online }
        let reconnected = try await connectedSession(host)
        let resumed = try await reconnected.voiceSnapshot()
        precondition(resumed.mode == nil)
        try await voice.inbox.submit {}
        precondition(device.input == nil && device.starts == starts)
        print("An offline transition ended dictation without reopening input")
    }

    private static func exercise(_ session: SessionHandle, _ voice: VoiceCoordinator,
                                 _ device: VirtualDevice) async throws {
        let id = session.id().generation
        let target = try await session.resolveSpeech(preferred: nil)
        let namespace = target.namespace
        let directory = try await session.screenAction(request: #"{"action":"speech_directory"}"#)
        guard let profile = try JSONSerialization.jsonObject(with: Data(directory.utf8)) as? [String: Any],
              let selected = profile["selected"] as? [String: Any],
              selected["namespace"] as? String == namespace,
              selected["revision"] as? String == target.revision,
              let speaker = selected["voice"] as? String, !speaker.isEmpty else {
            throw HostFailure.audioFailure
        }
        var failure: String?
        var previewOwner: String?
        voice.publish = { state in
            previewOwner = state["previewOwner"] as? String
            if let code = state["error"] as? String { failure = code }
        }
        func waitUntil(_ ready: () -> Bool) async throws {
            for _ in 0..<600 {
                if let failure {
                    print("Device signal", failure)
                    throw HostFailure.audioFailure
                }
                if ready() { return }
                try await Task.sleep(for: .milliseconds(50))
            }
            throw HostFailure.audioTimeout
        }

        do {
            try await voice.command(generation: id, action: "hands_free", argument: "") {
                // The system alert may preserve the initial intent, an explicit hangup cannot.
                voice.suspendAudio(preservePermissionRequest: true)
                try await voice.command(generation: id, action: "stop", argument: "") {
                    fatalError("Hangup requested microphone access")
                }
            }
            fatalError("A stale grant reopened a cancelled call")
        } catch HostFailure.cancelled {}
        try await voice.inbox.submit {}
        precondition(device.starts == 0 && device.input == nil)
        print("Hangup won over a late microphone grant")

        voice.recordingIntent.update("first", active: true)
        voice.recordingIntent.update("first", active: false)
        do {
            try await voice.command(generation: id, action: "dictation", argument: "first") {}
            fatalError("Opened the microphone after a release")
        } catch HostFailure.cancelled { }
        precondition(device.starts == 0)

        try await voice.preview(session, owner: "current", namespace: namespace, voice: speaker, chinese: true,
                                revision: target.revision, synthesisSpeed: nil)
        precondition(previewOwner == "current")
        try await voice.command(generation: id, action: "stop_preview", argument: "previous") {}
        precondition(previewOwner == "current")
        try await voice.command(generation: id, action: "stop_preview", argument: "current") {}
        precondition(previewOwner == nil)
        print("A pending voice sample stopped only for its requesting screen")

        let english = try await session.previewVoice(namespace: namespace, voice: speaker, chinese: false,
                                                     revision: target.revision, synthesisSpeed: nil)
        let chinese = try await session.previewVoice(namespace: namespace, voice: speaker, chinese: true,
                                revision: target.revision, synthesisSpeed: nil)
        try await voice.command(generation: id, action: "hands_free", argument: "") {
            voice.suspendAudio(preservePermissionRequest: true)
        }
        try await waitUntil { device.input != nil }
        try await voice.command(generation: id, action: "stop_preview", argument: "current") {}
        precondition(device.input != nil)
        try device.speak(english)
        try await waitUntil { device.outputs == 1 }
        precondition(device.starts == 2)
        guard case .playing(_, let event) = try await session.snapshot().voice.playback else {
            throw HostFailure.audioFailure
        }
        print("First hands-free reply reached the Swift output")
        try device.speak(chinese)
        try await waitUntil { device.outputs == 2 }
        precondition(device.starts == 3 && device.pauses.contains(true))
        for _ in 0..<600 {
            if case .listening = try await session.voiceSnapshot().capture { break }
            device.stopPlayback()
            try await Task.sleep(for: .milliseconds(50))
        }
        guard case .listening = try await session.voiceSnapshot().capture else { throw HostFailure.audioTimeout }
        try await voice.inbox.submit {}
        precondition(device.starts == 3 && device.input != nil)
        let completedBlocks = device.outputs
        try device.speak(english)
        try await waitUntil { device.outputs > completedBlocks }
        precondition(device.starts == 4)
        print("Natural playback kept the same input for the next short answer")
        try await voice.command(generation: id, action: "mute", argument: "") {}
        precondition(device.input == nil)
        print("Early end, late playback and interruption retained one recording")
        try await voice.command(generation: id, action: "unmute", argument: "") {}
        try await waitUntil { device.input != nil }
        device.onInterruption?()
        precondition(device.input == nil)
        try await voice.inbox.submit {}
        let voiceState = try await session.snapshot().voice
        precondition(voiceState.mode == nil && failure == "audio_interrupted")
        failure = nil
        let microphones = device.starts
        let beforeRead = device.outputs
        try await voice.command(generation: id, action: "read", argument: event) {}
        try await waitUntil { device.outputs > beforeRead }
        precondition(device.starts == microphones && device.input == nil)
        // A reply can have more than one phrase. Complete all queued buffers and
        // wait for the state transition before issuing the next microphone command.
        for _ in 0..<600 {
            if case .idle = try await session.voiceSnapshot().playback { break }
            device.stopPlayback()
            try await Task.sleep(for: .milliseconds(50))
        }
        guard case .idle = try await session.voiceSnapshot().playback else { throw HostFailure.audioTimeout }
        let outputCount = device.outputs
        precondition(device.input == nil && failure == nil && device.starts == microphones)
        print("Manual playback left input closed after a system interruption")

        voice.recordingIntent.update("older", active: true)
        try await voice.command(generation: id, action: "dictation", argument: "older") {}
        try await waitUntil { device.input != nil }
        voice.recordingIntent.update("older", active: false)
        try await voice.command(generation: id, action: "cancel_recording", argument: "older") {}
        try await waitUntil { device.input == nil }
        voice.recordingIntent.update("current", active: true)
        voice.recordingIntent.update("older", active: false)
        try await voice.command(generation: id, action: "dictation", argument: "current") {}
        try await waitUntil { device.input != nil }
        try device.speak(chinese, stopOnSilence: false)
        try await voice.inbox.submit {}
        for action in ["finish_recording", "cancel_recording"] {
            do {
                try await voice.command(generation: id, action: action, argument: "older") {}
                fatalError("A stale command affected the current capture")
            } catch HostFailure.cancelled { }
            precondition(device.input != nil)
        }
        voice.recordingIntent.update("current", active: false)
        try await voice.command(generation: id, action: "finish_recording", argument: "current") {}
        try await waitUntil { device.input == nil }
        for _ in 0..<400 {
            if try await session.snapshot().voice.mode == nil { break }
            try await Task.sleep(for: .milliseconds(50))
        }
        let finished = try await session.snapshot().voice
        precondition(finished.mode == nil && failure == nil && device.outputs == outputCount)
        print("Only the current recording could finish, without starting hands-free playback")
    }
}
