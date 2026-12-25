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
    typealias BargeIn = @Sendable () -> Void
    typealias PauseChange = @Sendable (Bool) -> Void

    private let capture: SpeechCapture
    private let onBargeIn: BargeIn
    private let onPauseChange: PauseChange
    private let publish: Publish
    private var frames = 0
    private var paused = false

    init(
        capture: SpeechCapture,
        onBargeIn: @escaping BargeIn = {},
        onPauseChange: @escaping PauseChange = { _ in },
        publish: @escaping Publish
    ) {
        self.capture = capture
        self.onBargeIn = onBargeIn
        self.onPauseChange = onPauseChange
        self.publish = publish
    }

    func accept(_ frame: Data, echoControlled: Bool) throws -> Bool {
        let observation = try capture.acceptFrame(pcm: frame, echoControlled: echoControlled)
        frames += 1
        let pauseChanged = observation.pausePlayback != paused
        if observation.signal == .start {
            paused = false
            onBargeIn()
        } else if pauseChanged {
            paused = observation.pausePlayback
            onPauseChange(observation.pausePlayback)
        }
        if frames == 1 || observation.signal != .none || frames.isMultiple(of: 3) || pauseChanged {
            publish(observation)
        }
        return observation.signal != .limitReached
    }
}
