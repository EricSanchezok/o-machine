// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import Foundation
import o_machine_roamie_ffi

/// Called exclusively on the serial microphone queue. Signals are immediate,
/// while the UI meter is sampled every three frames. Audio stays on this queue.
final class InputFrames: @unchecked Sendable {
    typealias Publish = @Sendable (SpeechSignal, Double) -> Void
    private let capture: SpeechCapture
    private let publish: Publish
    private var frames = 0

    init(capture: SpeechCapture, publish: @escaping Publish) {
        self.capture = capture
        self.publish = publish
    }

    func accept(_ frame: Data, echoControlled: Bool) throws -> Bool {
        let observation = try capture.acceptFrame(pcm: frame, echoControlled: echoControlled)
        frames += 1
        if observation.signal != .none || frames.isMultiple(of: 3) {
            publish(observation.signal, observation.level)
        }
        return observation.signal == .none || observation.signal == .start
    }
}
