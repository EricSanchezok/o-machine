// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import AVFAudio
import Foundation
@testable import RoamieNativeAudio
import o_machine_roamie_ffi

/// No hardware audio session. Stream irregular, multichannel sample blocks
/// through Apple's actual converter and the generated Rust detector.
@main
struct AudioProbe {
    @MainActor
    static func main() async throws {
        let file = try Data(contentsOf: URL(fileURLWithPath: CommandLine.arguments[1]))
        let speech = file.withUnsafeBytes { bytes in
            stride(from: 44, to: file.count, by: 2).map { offset in
                Float(bytes.loadUnaligned(fromByteOffset: offset, as: Int16.self)) / 32768
            }
        }
        for rate in [8_000.0, 16_000, 24_000, 44_100, 48_000] {
            try detect(rate: rate, speech: speech)
        }
        try playback()
        try await renderAcrossReconfiguration()
        try verifySessionRoutes()
        try routeChanges()
        try await interruptions(file)
        diagnosticScope()
        print("Speech endpointing, interrupted input and playback buffers passed")
    }

    private static func detect(rate: Double, speech: [Float]) throws {
        let source = AVAudioFormat(standardFormatWithSampleRate: rate, channels: 2)!
        let input = try InputConverter(source: source)
        let capture = SpeechCapture(mode: .handsFree)
        precondition(capture.preparePlayback())
        capture.playbackStarted()
        var signals: [SpeechSignal] = []
        var position = 0
        var finished = false
        var paused = false
        var elapsedMs = 0
        var frames = 0
        let chunks = [257, 101, 512, 420, 129, 89]
        for index in 0..<900 {
            let count = chunks[index % chunks.count]
            guard !finished else { break }
            let buffer = AVAudioPCMBuffer(pcmFormat: source, frameCapacity: AVAudioFrameCount(count))!
            buffer.frameLength = buffer.frameCapacity
            for i in 0..<count {
                let t = Double(position + i) / rate
                let offset = (t - 0.40) * 16_000
                let n = Int(floor(offset))
                var sample: Float = 0
                if n >= 0 && n + 1 < speech.count {
                    sample = speech[n] + Float(offset - Double(n)) * (speech[n + 1] - speech[n])
                }
                for channel in 0..<2 { buffer.floatChannelData![channel][i] = sample }
            }
            position += count
            finished = try !input.accept(buffer) { frame in
                precondition(frame.count == 640)
                frames += 1
                let value = try capture.acceptFrame(pcm: frame, echoControlled: true)
                paused = paused || value.pausePlayback
                elapsedMs = Int(value.elapsedMs)
                if value.signal != .none { signals.append(value.signal) }
                return value.signal != .end
            }
        }
        precondition(paused && signals == [.start, .end] && (70...150).contains(frames))
        precondition(elapsedMs >= 900 && !capture.preparePlayback())
        let next = try capture.acceptFrame(pcm: Data(count: 640), echoControlled: true)
        precondition(next.signal == .none && next.elapsedMs == 0)
        capture.discard()
        input.discard()
        print("Converted", Int(rate), "Hz into", frames, "frames")
    }

    @MainActor
    private static func interruptions(_ sample: Data) async throws {
        func drainMainQueue() async {
            await withCheckedContinuation { done in DispatchQueue.main.async { done.resume() } }
        }
        let capture = SpeechCapture(mode: .handsFree)
        let playback = CallPlayback()
        let input = InputFrames(capture: capture, playback: playback) { _ in }
        var decisions: [CallPlayback.Decision] = []
        playback.apply = { decisions.append($0) }
        precondition(playback.prepare(capture))

        // A short fragment pauses synthesis. Let the microphone finish the
        // decision before the main queue has processed the first edge.
        for i in 0..<10 {
            let offset = 44 + i * 640
            let frame = i < 2 ? sample.subdata(in: offset..<(offset + 640)) : Data(count: 640)
            _ = try input.accept(frame, echoControlled: true)
        }
        await drainMainQueue()
        precondition(decisions == [.ready])
        playback.update(.paused)
        playback.applyPending()
        precondition(decisions == [.ready, .paused])
        await drainMainQueue()
        playback.update(.interrupted)
        playback.update(.ready)
        await drainMainQueue()
        precondition(decisions == [.ready, .paused, .interrupted])
        playback.finish()
        precondition(playback.prepare(capture))
        playback.update(.paused)
        playback.finish()
        precondition(playback.prepare(capture))
        await drainMainQueue()
        precondition(decisions.last == .interrupted && decisions.count == 3)
        capture.discard()
        print("Ordered microphone decisions, confirmed interruption and stale playback passed")
    }

    @MainActor
    private static func diagnosticScope() {
        let trace = CallDiagnostics()
        trace.record(.start)
        precondition(trace.summary(for: "private-pairing").isEmpty)
        trace.bindToPairing("private-pairing")
        for _ in 0..<50 { trace.record(.paused); trace.record(.resumed) }
        trace.record(.output, category: "private-port")
        trace.record(.output, category: "speaker")
        trace.record(.output, category: "speaker")
        precondition(trace.summary(for: "different").isEmpty)
        let report = trace.summary(for: "private-pairing")
        precondition(report.split(separator: "\n").count == 65 && !report.contains("private"))
        precondition(report.contains("output unknown") && report.hasSuffix("output speaker"))
    }

    private static func routeChanges() throws {
        let builtIn = [AudioRoute(id: "auto", name: "auto"), AudioRoute(id: "speaker", name: "speaker")]
        let wired = builtIn + [AudioRoute(id: "earbuds", name: "wired")]
        func expectLoss(_ choice: CallOutput, _ ports: [AudioRoute], connected: Bool) throws {
            var output = choice
            do {
                _ = try output.resume(available: ports, accessoryConnected: connected)
                fatalError("Lost call output silently fell back to speaker")
            } catch is CallOutputLost {}
        }
        var output = CallOutput()
        let receiver = AudioRoute(id: "earpiece", name: "earpiece")
        precondition(output.usesAutomaticSpeaker && output.accepts(builtIn[1]) && !output.accepts(receiver))
        _ = try output.resume(available: wired, accessoryConnected: true)
        precondition(!output.usesAutomaticSpeaker && output.accepts(wired[2]) && !output.accepts(builtIn[1]))
        try expectLoss(output, builtIn, connected: false)
        output = CallOutput()
        _ = try output.resume(available: builtIn, accessoryConnected: false)
        output.observeAccessory()
        try expectLoss(output, builtIn, connected: false)
        output.select("earbuds", accessoryConnected: true)
        precondition(output.accepts(wired[2]) && !output.accepts(AudioRoute(id: "other", name: "wired")))
        try expectLoss(output, builtIn + [AudioRoute(id: "other", name: "bluetooth")], connected: true)
        output.select("earpiece", accessoryConnected: false)
        precondition(!output.usesAutomaticSpeaker && output.accepts(receiver) && !output.accepts(builtIn[1]))
        output.select("speaker", accessoryConnected: true)
        output.observeAccessory()
        let selected = try output.resume(available: builtIn, accessoryConnected: false)
        precondition(selected == "speaker")
    }

    @MainActor
    private final class Session: AudioSession {
        var snapshot = AudioPorts(accessories: [], outputs: [.init(id: "speaker", name: "speaker")], hasReceiver: true)
        var event: (@MainActor (SessionEvent) -> Void)?
        var requested: [String] = []

        func activate(_ mode: AudioRouteMode, notify: @escaping @MainActor (SessionEvent) -> Void) throws {
            event = notify
        }
        func ports() -> AudioPorts { snapshot }
        func route(inputID: String?, speaker: Bool) throws {
            requested.append(speaker ? "speaker" : inputID ?? "auto")
        }
        func release(reset: Bool) { event = nil }
    }

    @MainActor
    private static func verifySessionRoutes() throws {
        let session = Session()
        let routes = AudioRoutes(session: session)
        var lost = 0
        routes.onInterruption = { if $0 == .outputLost { lost += 1 } }
        let speaker = AudioRoute(id: "speaker", name: "speaker")
        let receiver = AudioRoute(id: "earpiece", name: "earpiece")
        let headset = AudioRoute(id: "hfp", name: "bluetooth")
        let wired = AudioRoute(id: "auto", name: "wired")
        let builtIn = session.snapshot
        try routes.activate(mode: .call)
        try routes.select("speaker")
        session.snapshot = AudioPorts(accessories: [], outputs: [wired], hasReceiver: true)
        session.event?(.changed)
        precondition(session.requested.last == "speaker" && !routes.outputReady)
        precondition(!routes.available.contains(receiver))
        session.snapshot = builtIn
        session.event?(.removed)
        precondition(routes.outputReady && lost == 0)
        session.snapshot = AudioPorts(accessories: [headset], outputs: [speaker], hasReceiver: true)
        try routes.select("auto")
        session.snapshot = AudioPorts(accessories: [headset], outputs: [receiver], hasReceiver: true)
        session.event?(.changed)
        precondition(!routes.outputReady && session.requested.last == headset.id)
        session.snapshot = AudioPorts(accessories: [headset], outputs: [headset], hasReceiver: true)
        session.event?(.changed)
        precondition(routes.outputReady && routes.currentID == headset.id)
        session.snapshot = builtIn
        session.event?(.removed)
        precondition(lost == 1 && !routes.outputReady)
        let stale = session.event
        routes.release(reset: true)
        session.snapshot = AudioPorts(accessories: [], outputs: [.init(id: "auto", name: "external")], hasReceiver: false)
        try routes.activate(mode: .call)
        stale?(.unavailable)
        precondition(routes.outputReady && lost == 1)
        routes.release(reset: true)
        print("Speaker overrides, wired, HFP, external outputs and stale callbacks passed")
    }

    @MainActor
    private static func renderAcrossReconfiguration() async throws {
        let engine = AVAudioEngine()
        let format = AVAudioFormat(standardFormatWithSampleRate: 24_000, channels: 1)!
        try engine.enableManualRenderingMode(.offline, format: format, maximumFrameCount: 256)
        let device = VoiceDevice(session: Session(), makeEngine: { engine })
        var interruptions = 0
        device.onInterruption = { _ in interruptions += 1 }
        try device.start(playing: true, mode: .mediaPlayback, onFrame: nil, onFailure: {})
        defer { device.stop(resetRoute: true) }
        let output = AVAudioPCMBuffer(pcmFormat: format, frameCapacity: 256)!
        func render() throws -> Float {
            let status = try engine.renderOffline(256, to: output)
            precondition(status == .success && output.frameLength == 256)
            return output.floatChannelData![0][128]
        }
        var wave = Data(repeating: 0, count: 44)
        wave[24] = 0xc0
        wave[25] = 0x5d
        wave[41] = 4
        for value in [Int16(8192), Int16(16384)] {
            wave.append(contentsOf: Array(repeating: value, count: 256).withUnsafeBytes { Array($0) })
        }
        var starts = 0
        var meters = 0
        device.setPlaybackPaused(true)
        let task = Task { @MainActor in
            try await device.play(wave, onStart: { starts += 1 }) { _ in meters += 1 }
        }
        try await Task.sleep(for: .milliseconds(30))
        let paused = try render()
        precondition(paused == 0 && starts == 0 && meters == 0)
        device.setPlaybackPaused(false)
        precondition(starts == 1 && meters == 0)
        let first = try render()
        precondition(abs(first - 0.25) < 0.001)
        engine.stop()
        device.setPlaybackPaused(true)
        device.setPlaybackPaused(false)
        NotificationCenter.default.post(name: .AVAudioEngineConfigurationChange, object: engine)
        for _ in 0..<80 where !engine.isRunning { try await Task.sleep(for: .milliseconds(10)) }
        precondition(engine.isRunning && interruptions == 0)
        let second = try render()
        precondition(abs(second - 0.5) < 0.001 && starts == 1)
        try await task.value
        precondition(meters > 0)
        // The graph can stay running even when its render callback is starved.
        // A stopped player must cancel quickly, and a starved one must time out.
        let cancelled = Task { @MainActor in
            try await device.play(wave, onStart: { starts += 1 }) { _ in meters += 1 }
        }
        for _ in 0..<50 where starts < 2 { try await Task.sleep(for: .milliseconds(10)) }
        precondition(starts == 2)
        device.stopPlayback()
        do {
            try await cancelled.value
            fatalError("Stopped output completed a pending block")
        } catch let error as AudioDeviceFailure {
            guard case .interrupted = error else { throw error }
        }
        let began = ContinuousClock.now
        do {
            try await device.play(wave, onStart: { starts += 1 }) { _ in meters += 1 }
            fatalError("Playback completed without rendering")
        } catch let error as AudioDeviceFailure {
            guard case .interrupted = error else { throw error }
        }
        precondition(starts == 3 && ContinuousClock.now - began >= .seconds(2))
        let silence = try render()
        precondition(silence == 0)

        // A queued graph change must not reopen the device after hangup.
        engine.stop()
        NotificationCenter.default.post(name: .AVAudioEngineConfigurationChange, object: engine)
        await Task.yield()
        device.stop(resetRoute: true)
        try await Task.sleep(for: .milliseconds(150))
        precondition(!engine.isRunning)
        print("Offline audio retained exact unread frames through engine stop, resume and hangup")
    }

    private static func playback() throws {
        let format = AVAudioFormat(standardFormatWithSampleRate: 24_000, channels: 1)!
        var wave = Data(repeating: 0, count: 44)
        wave[24] = 0xc0
        wave[25] = 0x5d
        wave[40] = 4
        wave.append(contentsOf: [0, 0x80, 0xff, 0x7f])
        let buffer = try PlaybackBuffer(wave: wave, format: format)
        let samples = buffer.samples.floatChannelData![0]
        precondition(samples[0] == -1 && samples[1] > 0.99)
        precondition(buffer.meters == [1])
        buffer.samples.clearSamples()
        precondition(samples[0] == 0 && samples[1] == 0)
        wave[40] = 6
        do {
            _ = try PlaybackBuffer(wave: wave, format: format)
            fatalError("Accepted invalid PCM length")
        } catch { }
    }
}
