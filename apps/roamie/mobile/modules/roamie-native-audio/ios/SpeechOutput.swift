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
            throw AudioDeviceFailure.invalidFormat
        }
        let count = bytes / 2
        guard let samples = AVAudioPCMBuffer(pcmFormat: format, frameCapacity: AVAudioFrameCount(count)),
              let floats = samples.floatChannelData?.pointee else { throw AudioDeviceFailure.unavailable }
        samples.frameLength = AVAudioFrameCount(count)
        var levels: [Double] = []
        try wave.withUnsafeBytes { source in
            guard source.loadUnaligned(fromByteOffset: 24, as: UInt32.self) == 24_000,
                  source.loadUnaligned(fromByteOffset: 40, as: UInt32.self) == bytes else {
                throw AudioDeviceFailure.invalidFormat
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

/// The render callback can run on an audio thread. It never waits for the
/// main actor and only advances the cursor for frames it actually supplies.
/// https://developer.apple.com/documentation/avfaudio/avaudiosourcenode/init(format:renderblock:)
private final class SpeechFrames: @unchecked Sendable {
    private let lock = NSLock()
    private var samples: AVAudioPCMBuffer?
    private var offset = 0
    private var enabled = false

    func load(_ buffer: AVAudioPCMBuffer) {
        lock.withLock {
            samples = buffer
            enabled = false
            offset = 0
        }
    }

    func clear() {
        lock.withLock {
            enabled = false
            samples = nil
        }
    }

    func setEnabled(_ enabled: Bool) { lock.withLock { self.enabled = enabled } }
    var progress: Int { lock.withLock { offset } }

    func render(silent: UnsafeMutablePointer<ObjCBool>, time: UnsafePointer<AudioTimeStamp>,
                count: AVAudioFrameCount, output: UnsafeMutablePointer<AudioBufferList>) -> OSStatus {
        let frames = Int(count)
        let buffer = output.pointee.mBuffers
        guard let address = buffer.mData, output.pointee.mNumberBuffers == 1,
              Int(buffer.mDataByteSize) >= frames * MemoryLayout<Float>.size else { return kAudio_ParamError }
        let destination = address.assumingMemoryBound(to: Float.self)
        destination.update(repeating: 0, count: frames)
        silent.pointee = true
        guard lock.try() else { return noErr }
        defer { lock.unlock() }
        guard enabled, let samples, let channel = samples.floatChannelData?[0] else { return noErr }
        let available = min(frames, Int(samples.frameLength) - offset)
        guard available > 0 else { return noErr }
        destination.update(from: channel.advanced(by: offset), count: available)
        offset += available
        silent.pointee = false
        return noErr
    }
}

/// The source stays connected through pauses. A stopped engine simply stops
/// pulling samples, so there is no player-node resume racing a hardware change.
@MainActor
final class SpeechOutput {
    private let frames = SpeechFrames()
    private let source: AVAudioSourceNode
    private let format: AVAudioFormat
    private var sequence: UInt64 = 0
    private var paused = false
    private var onStart: (@MainActor () -> Void)?
    private(set) var hasActivePlayback = false

    init(engine: AVAudioEngine) throws {
        guard let format = AVAudioFormat(standardFormatWithSampleRate: 24_000, channels: 1) else {
            throw AudioDeviceFailure.invalidFormat
        }
        self.format = format
        source = AVAudioSourceNode(format: format, renderBlock: frames.render)
        engine.attach(source)
        engine.connect(source, to: engine.mainMixerNode, format: format)
    }

    func play(_ wave: Data, onStart: @escaping @MainActor () -> Void,
              onMeter: @escaping @MainActor (Double) -> Void) async throws {
        try Task.checkCancellation()
        guard !hasActivePlayback else { throw AudioDeviceFailure.interrupted }
        let buffer = try PlaybackBuffer(wave: wave, format: format)
        sequence &+= 1
        let part = sequence
        frames.load(buffer.samples)
        hasActivePlayback = true
        self.onStart = onStart
        defer {
            if sequence == part { clear() }
            buffer.samples.clearSamples()
        }
        if !paused { resume() }
        let total = Int(buffer.samples.frameLength)
        var previous = 0
        var lastMeter = -1
        var deadline = ContinuousClock.now + .seconds(2)
        while sequence == part {
            try Task.checkCancellation()
            let rendered = frames.progress
            if rendered > previous {
                let index = (rendered - 1) / 1_440
                if lastMeter != index {
                    lastMeter = index
                    onMeter(buffer.meters[index])
                }
                if rendered == total { return }
            }
            if paused || previous != rendered { deadline = .now + .seconds(2) }
            guard .now < deadline else { throw AudioDeviceFailure.interrupted }
            previous = rendered
            try await Task.sleep(for: .milliseconds(8))
        }
        throw AudioDeviceFailure.interrupted
    }

    // Wait only once for the final hardware buffer, never between Speech blocks.
    func drain() async throws {
        let latency = source.outputPresentationLatency
        guard latency.isFinite, latency > 0 else { return }
        let part = sequence
        try await Task.sleep(for: .seconds(min(latency, 2)))
        guard sequence == part else { throw AudioDeviceFailure.interrupted }
    }

    private func resume() {
        guard hasActivePlayback else { return }
        onStart?()
        onStart = nil
        frames.setEnabled(true)
    }

    func setPaused(_ value: Bool) {
        guard paused != value else { return }
        paused = value
        if paused { frames.setEnabled(false) } else { resume() }
    }

    private func clear() {
        frames.clear()
        hasActivePlayback = false
        onStart = nil
    }

    func stop() {
        sequence &+= 1
        paused = false
        clear()
    }
}
