// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import Foundation
import o_machine_roamie_ffi

/// Called exclusively on the serial microphone queue. Signals are immediate,
/// as is microphone readiness. Sample the UI meter every three frames after that.
final class InputFrames: @unchecked Sendable {
    typealias Publish = @Sendable (CaptureObservation) -> Void
    private let capture: SpeechCapture
    private let publish: Publish
    private var frames = 0
    private var paused = false

    init(capture: SpeechCapture, publish: @escaping Publish) {
        self.capture = capture
        self.publish = publish
    }

    func accept(_ frame: Data, echoControlled: Bool) throws -> Bool {
        let observation = try capture.acceptFrame(pcm: frame, echoControlled: echoControlled)
        frames += 1
        if frames == 1 || observation.signal != .none || frames.isMultiple(of: 3) || observation.pausePlayback != paused {
            paused = observation.pausePlayback
            publish(observation)
        }
        return observation.signal == .none || observation.signal == .start
    }
}
