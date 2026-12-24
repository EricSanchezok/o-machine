// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import Foundation
import o_machine_roamie_ffi

@MainActor
final class VoiceTurn {
    let id = UUID()
    let session: SessionHandle
    let operation: String?
    var playback: String?
    var capture: SpeechCapture?
    var observation: CaptureObservation?
    var playing = false
    let handsFree: Bool
    let recordingId: String?
    var task: Task<Void, Never>?
    let previewOwner: String?
    var preview: Bool { previewOwner != nil }

    init(session: SessionHandle, operation: String?, previewOwner: String? = nil,
         handsFree: Bool = false, recordingId: String? = nil) {
        self.handsFree = handsFree
        self.recordingId = recordingId
        self.session = session
        self.operation = operation
        self.previewOwner = previewOwner
    }
}
