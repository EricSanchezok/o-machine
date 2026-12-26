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
        try await pausedWatchdog()
        try await interChunkPause()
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
        capture.playbackFinished()
        precondition(playback.prepare(capture))
        playback.update(.paused)
        playback.finish()
        capture.playbackFinished()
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
        trace.record(.output, route: "private-port")
        trace.record(.output, route: "speaker")
        trace.record(.output, route: "speaker")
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
    private final class StepClock {
        private var sleeper: CheckedContinuation<Void, Error>?
        private var waiter: CheckedContinuation<Void, Never>?

        func sleep(_: Int) async throws {
            try Task.checkCancellation()
            try await withTaskCancellationHandler {
                try await withCheckedThrowingContinuation { (continuation: CheckedContinuation<Void, Error>) in
                    if Task.isCancelled {
                        continuation.resume(throwing: CancellationError())
                        return
                    }
                    sleeper = continuation
                    let pending = waiter
                    waiter = nil
                    pending?.resume()
                }
            } onCancel: {
                Task { @MainActor [weak self] in
                    guard let continuation = self?.sleeper else { return }
                    self?.sleeper = nil
                    continuation.resume(throwing: CancellationError())
                }
            }
        }

        func tick() async {
            if sleeper == nil {
                await withCheckedContinuation { waiter = $0 }
            }
            guard let continuation = sleeper else { fatalError("Expected pending drain step") }
            sleeper = nil
            continuation.resume()
        }

        func waitNextStep() async {
            if sleeper != nil { return }
            await withCheckedContinuation { waiter = $0 }
        }
    }

    @MainActor
    private static func pausedWatchdog() async throws {
        var paused = true
        var active = true
        var completed = false
        let clock = StepClock()
        let task = Task { @MainActor in
            let expired = try await SpeechOutput.waitUnpausedDrain(
                timeoutMs: 60, stepMs: 10,
                isPaused: { paused }, isActive: { active },
                sleep: { try await clock.sleep($0) }
            )
            completed = true
            return expired
        }
        // Stay paused well beyond the 60ms unpaused drain timeout (12 * 10ms = 120ms).
        for _ in 0..<12 {
            await clock.tick()
            await clock.waitNextStep()
            precondition(!completed, "Drain watchdog expired while playback was paused")
        }
        // Resume unpaused: first 5 steps (50ms) remain active; the 6th (60ms) expires.
        paused = false
        for _ in 0..<5 {
            await clock.tick()
            await clock.waitNextStep()
            precondition(!completed, "Drain watchdog expired before unpaused budget elapsed")
        }
        await clock.tick()
        let expired = try await task.value
        precondition(completed && expired, "Drain watchdog did not expire after resuming unpaused")

        // Deactivating while paused exits cleanly without expiring.
        paused = true
        let cancelClock = StepClock()
        let cancelled = Task { @MainActor in
            try await SpeechOutput.waitUnpausedDrain(
                timeoutMs: 60, stepMs: 10,
                isPaused: { paused }, isActive: { active },
                sleep: { try await cancelClock.sleep($0) }
            )
        }
        await cancelClock.tick()
        await cancelClock.waitNextStep()
        active = false
        await cancelClock.tick()
        let cancelledExpired = try await cancelled.value
        precondition(!cancelledExpired)
    }

    @MainActor
    private static func interChunkPause() async throws {
        // Verify setPaused(true) while idle between chunks keeps AVAudioPlayerNode paused
        // when the next chunk is scheduled (no unpaused chunk N+1 leak).
        let engine = AVAudioEngine()
        let output = try SpeechOutput(engine: engine)
        var wave = Data(repeating: 0, count: 44 + 24_000 * 2 / 10)
        wave[24] = 0xc0
        wave[25] = 0x5d
        let dataLen = UInt32(wave.count - 44).littleEndian
        withUnsafeBytes(of: dataLen) { bytes in
            wave.replaceSubrange(40..<44, with: bytes)
        }
        // Pause while current == nil (between chunks).
        output.setPaused(true)
        var metered = false
        var started = false
        var startedWaiter: CheckedContinuation<Void, Never>?
        let task = Task { @MainActor in
            started = true
            startedWaiter?.resume()
            startedWaiter = nil
            try await output.play(wave) { _ in metered = true }
        }
        if !started {
            await withCheckedContinuation { startedWaiter = $0 }
        }
        // `play` runs synchronously on MainActor until its continuation suspends,
        // so the buffer is scheduled and the meter loop is running before we sleep.
        precondition(output.hasActivePlayback && !output.isNodePlaying)
        try await Task.sleep(for: .milliseconds(80))
        precondition(!metered && output.hasActivePlayback && !output.isNodePlaying,
                     "Paused SpeechOutput emitted meter / played chunk while paused")
        output.stop()
        do {
            try await task.value
            fatalError("Expected stop() to interrupt paused playback")
        } catch let error as RoamieNativeAudio.AudioFailure {
            guard case .interrupted = error else {
                fatalError("Unexpected audio failure: \(error)")
            }
        }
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
