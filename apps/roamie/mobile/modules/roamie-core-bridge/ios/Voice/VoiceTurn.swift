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
    var task: Task<Void, Never>?
    var interrupted = false
    var endedBeforeAdoption = false
    let previewOwner: String?
    var preview: Bool { previewOwner != nil }

    init(session: SessionHandle, operation: String?, previewOwner: String? = nil) {
        self.session = session
        self.operation = operation
        self.previewOwner = previewOwner
    }
}
