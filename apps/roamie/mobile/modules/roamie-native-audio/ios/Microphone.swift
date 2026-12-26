// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import AVFAudio
import CoreAudio
import Foundation

enum AudioDeviceFailure: Error {
    case unavailable, invalidFormat, interrupted
}

/// The tap lends its buffer only for the callback. Copy into a fixed pool and
/// perform conversion and detection serially, away from the audio render thread.
final class Microphone: @unchecked Sendable {
    private let node: AVAudioInputNode
    private let queue = DispatchQueue(label: "dev.omachine.roamie.input", qos: .userInteractive)
    private let lock = NSLock()
    private let buffers: [AVAudioPCMBuffer]
    private var available: [Int]
    private var active = true
    private let converter: InputConverter
    private let onFailure: @Sendable () -> Void
    private let onFrame: InputHandler
    private let echoControlled: Bool

    init(node: AVAudioInputNode, onFrame: @escaping InputHandler,
         onFailure: @escaping @Sendable () -> Void) throws {
        let format = node.outputFormat(forBus: 0)
        self.node = node
        self.onFrame = onFrame
        self.onFailure = onFailure
        echoControlled = node.isVoiceProcessingEnabled
        converter = try InputConverter(source: format)
        let capacity = AVAudioFrameCount(ceil(format.sampleRate / 4))
        var pool: [AVAudioPCMBuffer] = []
        for _ in 0..<4 {
            guard let buffer = AVAudioPCMBuffer(pcmFormat: format, frameCapacity: capacity) else {
                throw AudioDeviceFailure.unavailable
            }
            pool.append(buffer)
        }
        buffers = pool
        available = Array(pool.indices)
        node.installTap(onBus: 0, bufferSize: AVAudioFrameCount(format.sampleRate / 50),
                        format: format) { [weak self] buffer, _ in
            self?.receive(buffer)
        }
    }

    private func receive(_ input: AVAudioPCMBuffer) {
        guard input.frameLength > 0 else { return }
        lock.lock()
        guard active else { lock.unlock(); return }
        guard let slot = available.popLast() else {
            active = false
            lock.unlock()
            onFailure()
            return
        }
        lock.unlock()
        let work = buffers[slot]
        guard input.frameLength <= work.frameCapacity, input.format == work.format else {
            fail()
            return
        }
        work.frameLength = input.frameLength
        let source = UnsafeMutableAudioBufferListPointer(UnsafeMutablePointer(mutating: input.audioBufferList))
        let target = UnsafeMutableAudioBufferListPointer(work.mutableAudioBufferList)
        for index in source.indices {
            guard source[index].mDataByteSize == target[index].mDataByteSize,
                  let from = source[index].mData, let to = target[index].mData else {
                fail()
                return
            }
            to.copyMemory(from: from, byteCount: Int(source[index].mDataByteSize))
        }
        // A slot belongs exclusively to this work item until it is returned.
        queue.async { [self] in
            let work = buffers[slot]
            defer {
                work.clearSamples()
                lock.withLock { available.append(slot) }
            }
            guard lock.withLock({ active }) else { return }
            do {
                let more = try converter.accept(work) { frame in
                    guard self.lock.withLock({ self.active }) else { return false }
                    return try self.onFrame(frame, self.echoControlled)
                }
                if !more { lock.withLock { active = false } }
            } catch { fail() }
        }
    }

    private func fail() {
        let wasActive = lock.withLock {
            let result = active
            active = false
            return result
        }
        if wasActive { onFailure() }
    }

    func stop() {
        lock.withLock { active = false }
        node.removeTap(onBus: 0)
        queue.sync { converter.discard() }
    }
}
