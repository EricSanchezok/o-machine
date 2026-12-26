// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import Foundation
import o_machine_roamie_ffi

/// Called exclusively on the serial microphone queue. Barge-in and pause edges
/// fast-path directly to speaker control while ordered observations and signals
/// flow into the coordinator inbox.
final class InputFrames: @unchecked Sendable {
    typealias Publish = @Sendable (CaptureObservation) -> Void

    private let capture: SpeechCapture
    private let playback: CallPlayback?
    private let publish: Publish
    private var frames = 0

    init(
        capture: SpeechCapture,
        playback: CallPlayback?,
        publish: @escaping Publish
    ) {
        self.capture = capture
        self.playback = playback
        self.publish = publish
    }

    func accept(_ frame: Data, echoControlled: Bool) throws -> Bool {
        let observation = try capture.acceptFrame(pcm: frame, echoControlled: echoControlled)
        frames += 1
        let decision: CallPlayback.Decision = observation.signal == .start
            ? .interrupted : (observation.pausePlayback ? .paused : .ready)
        let pauseChanged = playback?.update(decision) == true
        if frames == 1 || observation.signal != .none || frames.isMultiple(of: 3) || pauseChanged {
            publish(observation)
        }
        return observation.signal != .limitReached
    }
}
