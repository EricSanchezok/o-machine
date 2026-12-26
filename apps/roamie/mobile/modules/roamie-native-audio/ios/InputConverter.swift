// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import AVFAudio
import CoreAudio
import Foundation

/// One continuous resampler per device stream. The device can change buffer
/// length from one callback to the next, including on Bluetooth routes.
final class InputConverter {
    private static let rate = 16_000.0
    private static let frameBytes = 640
    private let converter: AVAudioConverter
    private let output: AVAudioPCMBuffer
    private var pending = Data(capacity: frameBytes)

    init(source: AVAudioFormat) throws {
        guard source.sampleRate >= 8_000, source.sampleRate <= 192_000,
              source.channelCount > 0,
              let destination = AVAudioFormat(commonFormat: .pcmFormatInt16,
                  sampleRate: Self.rate, channels: 1, interleaved: false),
              let converter = AVAudioConverter(from: source, to: destination),
              let output = AVAudioPCMBuffer(pcmFormat: destination, frameCapacity: 4_256) else {
            throw AudioDeviceFailure.invalidFormat
        }
        self.converter = converter
        self.output = output
    }

    func accept(_ input: AVAudioPCMBuffer, onFrame: (Data) throws -> Bool) throws -> Bool {
        guard input.frameLength > 0, input.format == converter.inputFormat,
              Double(input.frameLength) <= ceil(input.format.sampleRate / 4) else {
            throw AudioDeviceFailure.invalidFormat
        }
        var supplied = false
        var conversionError: NSError?
        output.frameLength = 0
        defer { output.clearSamples() }
        let status = converter.convert(to: output, error: &conversionError) { count, flag in
            guard !supplied, count > 0 else {
                flag.pointee = .noDataNow
                return nil
            }
            flag.pointee = .haveData
            supplied = true
            return input
        }
        guard supplied, conversionError == nil, status != .error, let samples = output.int16ChannelData else {
            throw AudioDeviceFailure.invalidFormat
        }
        let bytes = UnsafeRawBufferPointer(start: samples.pointee, count: Int(output.frameLength) * 2)
        var offset = 0
        while offset < bytes.count {
            let end = min(bytes.count, offset + Self.frameBytes - pending.count)
            pending.append(contentsOf: bytes[offset..<end])
            offset = end
            if pending.count == Self.frameBytes {
                defer { discard() }
                if try !onFrame(pending) { return false }
            }
        }
        return true
    }

    func discard() {
        pending.resetBytes(in: pending.indices)
        pending.removeAll(keepingCapacity: true)
    }
}

extension AVAudioPCMBuffer {
    func clearSamples() {
        for buffer in UnsafeMutableAudioBufferListPointer(mutableAudioBufferList) {
            if let data = buffer.mData { memset(data, 0, Int(buffer.mDataByteSize)) }
        }
    }
}
