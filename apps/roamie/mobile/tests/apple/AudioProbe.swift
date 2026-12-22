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
    static func main() throws {
        for rate in [8_000.0, 16_000, 24_000, 44_100, 48_000] {
            try detect(rate: rate)
        }
        try playback()
        print("Speech endpointing, interrupted input and playback buffers passed")
    }

    private static func detect(rate: Double) throws {
        let source = AVAudioFormat(standardFormatWithSampleRate: rate, channels: 2)!
        let input = try InputConverter(source: source)
        let capture = SpeechCapture(mode: .bargeIn)
        var signals: [SpeechSignal] = []
        var position = 0
        var finished = false
        var frames = 0
        let chunks = [257, 101, 512, 420, 129, 89]
        for index in 0..<600 {
            let count = chunks[index % chunks.count]
            guard !finished else { break }
            let buffer = AVAudioPCMBuffer(pcmFormat: source, frameCapacity: AVAudioFrameCount(count))!
            buffer.frameLength = buffer.frameCapacity
            for i in 0..<count {
                let t = Double(position + i) / rate
                let sample: Float = t >= 0.4 && t < 1.2 ? Float(sin(2 * .pi * 440 * t) * 0.3) : 0
                for channel in 0..<2 { buffer.floatChannelData![channel][i] = sample }
            }
            position += count
            finished = try !input.accept(buffer) { frame in
                precondition(frame.count == 640)
                frames += 1
                let value = try capture.acceptFrame(pcm: frame, echoControlled: true)
                if value.signal != .none { signals.append(value.signal) }
                return value.signal != .end
            }
        }
        precondition(signals == [.start, .end] && (90...96).contains(frames))
        let utterance = try capture.finishWave()
        precondition(utterance.count > 49_000 && utterance.count < 57_000)
        input.discard()
        print("Converted", Int(rate), "Hz into", frames, "frames")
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
