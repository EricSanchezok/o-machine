// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import Foundation
import o_machine_roamie_ffi

@MainActor
final class VoiceTurn {
    let id = UUID()
    let session: SessionHandle
    var operation: String?
    var capture: SpeechCapture?
    var observation: CaptureObservation?
    var playing = false
    let handsFree: Bool
    var task: Task<Void, Never>?
    var awaitingCapture = false
    var speechBeforeAdoption = false
    var endedBeforeAdoption = false
    let previewOwner: String?
    var preview: Bool { previewOwner != nil }

    init(session: SessionHandle, operation: String?, previewOwner: String? = nil, handsFree: Bool = false) {
        self.handsFree = handsFree
        self.session = session
        self.operation = operation
        self.previewOwner = previewOwner
    }
}
