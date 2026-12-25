// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import AVFAudio
import Foundation

/// Speech returns validated canonical PCM16 WAV. Decode only the fixed header
/// layout and never allocate according to a length supplied inside the file.
struct PlaybackBuffer {
    let samples: AVAudioPCMBuffer
    let meters: [Double]

    init(wave: Data, format: AVAudioFormat) throws {
        let bytes = wave.count - 44
        guard bytes > 0, bytes <= 25 * 24_000 * 2, bytes.isMultiple(of: 2),
              format.sampleRate == 24_000, format.channelCount == 1 else {
            throw AudioFailure.invalidFormat
        }
        let count = bytes / 2
        guard let samples = AVAudioPCMBuffer(pcmFormat: format, frameCapacity: AVAudioFrameCount(count)),
              let floats = samples.floatChannelData?.pointee else { throw AudioFailure.unavailable }
        samples.frameLength = AVAudioFrameCount(count)
        var levels: [Double] = []
        try wave.withUnsafeBytes { source in
            guard source.loadUnaligned(fromByteOffset: 24, as: UInt32.self) == 24_000,
                  source.loadUnaligned(fromByteOffset: 40, as: UInt32.self) == bytes else {
                throw AudioFailure.invalidFormat
            }
            var energy = 0.0
            var size = 0
            for index in 0..<count {
                let value = source.loadUnaligned(fromByteOffset: 44 + index * 2, as: Int16.self)
                floats[index] = Float(value) / 32768
                energy += Double(value) * Double(value)
                size += 1
                if size == 1_440 || index == count - 1 {
                    levels.append(min(1, sqrt(energy / Double(size)) / 7200))
                    energy = 0
                    size = 0
                }
            }
        }
        self.samples = samples
        self.meters = levels
    }
}

/// Each continuation belongs to one scheduled buffer. A completion delivered
/// after stop must never resume a newer playback or restart capture.
@MainActor
final class SpeechOutput {
    private let node = AVAudioPlayerNode()
    private let format: AVAudioFormat
    private var current: CheckedContinuation<Void, Error>?
    private var sequence: UInt64 = 0
    private var paused = false

    var hasActivePlayback: Bool { current != nil }
    var isNodePlaying: Bool { node.isPlaying }

    init(engine: AVAudioEngine) throws {
        guard let format = AVAudioFormat(standardFormatWithSampleRate: 24_000, channels: 1) else {
            throw AudioFailure.invalidFormat
        }
        self.format = format
        engine.attach(node)
        engine.connect(node, to: engine.mainMixerNode, format: format)
    }

    func play(_ wave: Data, onMeter: @escaping @MainActor (Double) -> Void) async throws {
        try Task.checkCancellation()
        guard current == nil else { throw AudioFailure.interrupted }
        let buffer = try PlaybackBuffer(wave: wave, format: format)
        defer { buffer.samples.clearSamples() }
        sequence &+= 1
        let part = sequence
        let meter = Task { [weak self] in
            for value in buffer.meters {
                while self?.paused == true {
                    try await Task.sleep(for: .milliseconds(20))
                    guard !Task.isCancelled, self?.sequence == part else { return }
                }
                guard !Task.isCancelled, self?.sequence == part else { return }
                onMeter(value)
                try await Task.sleep(nanoseconds: 60_000_000)
            }
            let expired = try await Self.waitUnpausedDrain(
                isPaused: { self?.paused == true },
                isActive: { self?.sequence == part }
            )
            if expired, self?.sequence == part { self?.stop() }
        }
        defer { meter.cancel() }
        try await withTaskCancellationHandler {
            try await withCheckedThrowingContinuation { continuation in
                current = continuation
                if paused, node.isPlaying { node.pause() }
                node.scheduleBuffer(buffer.samples, completionCallbackType: .dataPlayedBack) { [weak self] _ in
                    Task { @MainActor in self?.finish(part) }
                }
                if !paused && !node.isPlaying { node.play() }
            }
        } onCancel: {
            Task { @MainActor [weak self] in
                if self?.sequence == part { self?.stop() }
            }
        }
    }

    static func waitUnpausedDrain(
        timeoutMs: Int = 2_000,
        stepMs: Int = 20,
        isPaused: @MainActor () -> Bool,
        isActive: @MainActor () -> Bool,
        sleep: @MainActor (Int) async throws -> Void = { try await Task.sleep(for: .milliseconds($0)) }
    ) async throws -> Bool {
        var remainingMs = timeoutMs
        while remainingMs > 0 {
            try await sleep(stepMs)
            guard !Task.isCancelled, isActive() else { return false }
            if !isPaused() { remainingMs -= stepMs }
        }
        return !Task.isCancelled && isActive()
    }

    private func finish(_ part: UInt64) {
        guard sequence == part else { return }
        let continuation = current
        current = nil
        continuation?.resume()
    }

    func setPaused(_ value: Bool) {
        guard paused != value else { return }
        paused = value
        if paused {
            if node.isPlaying { node.pause() }
        } else if current != nil {
            node.play()
        }
    }

    func stop() {
        sequence &+= 1
        paused = false
        let continuation = current
        current = nil
        node.stop()
        continuation?.resume(throwing: AudioFailure.interrupted)
    }
}
